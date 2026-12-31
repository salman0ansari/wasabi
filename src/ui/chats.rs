//! What the app does: applying changes from WhatsApp, opening chats, loading
//! messages, search, drafts and sending.
use super::*;
use crate::wa::account::Request;

/// Positions in the current snapshot, in display order. No second copy
/// of names, previews or drafts. Count badges once per snapshot or filter
/// change, even when only a few of the rows are on screen.
#[derive(Default)]
pub(super) struct Inbox {
    pub rows: Vec<usize>,
    pub unread: usize,
    pub favourites: usize,
    pub archived: Option<usize>,
    selected: Option<usize>,
}

impl Inbox {
    fn rebuild(
        &mut self,
        chats: &[ChatSummary],
        selected: Option<&str>,
        archive: bool,
        filter: nav::Filter,
    ) {
        self.rows.clear();
        self.unread = 0;
        self.favourites = 0;
        self.archived = None;
        self.selected = None;
        for (ix, chat) in chats.iter().enumerate() {
            if Some(chat.jid.as_str()) == selected {
                self.selected = Some(ix);
            }
            if chat.archived {
                *self.archived.get_or_insert(0) += usize::from(chat.unread > 0);
            } else if chat.unread > 0 {
                self.unread += 1;
                self.favourites += usize::from(chat.favorite);
            }
            if chat.archived == archive && filter.matches(chat) {
                self.rows.push(ix);
            }
        }
    }
}

/// What the chat list and the Updates page show.
#[derive(Default)]
pub(super) struct Loaded {
    chats: Vec<ChatSummary>,
    own_jid: Option<String>,
    own_name: Option<String>,
    channels: Vec<ChatSummary>,
    posters: Vec<crate::model::StatusPoster>,
    blocked: std::collections::HashSet<String>,
}

/// Start the first read while the window and renderer are being set up.
/// A slow disk or a busy database must never hold up the first frame.
pub(crate) struct InitialInbox(tokio::sync::oneshot::Receiver<Option<Loaded>>);

impl InitialInbox {
    pub(crate) fn start(paths: Paths) -> Self {
        let (tx, rx) = tokio::sync::oneshot::channel();
        background().spawn_blocking(move || {
            let _ = tx.send(load(&paths).ok());
        });
        Self(rx)
    }

    pub(super) fn show(mut self, app: &mut Wasabi) {
        if let Ok(loaded) = self.0.try_recv() {
            if let Some(loaded) = loaded {
                app.show_chats(loaded);
            }
            return;
        }
        // Join the normal refresh sequence so a newer update wins. The
        // account check in wait also discards this result after unlink.
        app.chats_refresh.begin();
        app.wait(self.0, |this, result, _| {
            this.finish_chats(result.ok().flatten());
        })
        .detach();
    }
}

pub(super) fn load(paths: &Paths) -> anyhow::Result<Loaded> {
    read_on(&INBOX, paths, |s| {
        Ok(Loaded {
            chats: s.chats()?,
            own_jid: s.meta("own_pn")?.or(s.meta("own_lid")?),
            own_name: s.meta("own_name")?,
            channels: s.channels()?,
            posters: s.status_posters(updates::since())?,
            blocked: s.blocked()?,
        })
    })
}

/// How long typing has to pause before a search starts.
const TYPING_PAUSE: std::time::Duration = std::time::Duration::from_millis(150);

/// Messages found at a time.
const FOUND: usize = 100;

impl Wasabi {
    /// Returns whether there is anything new to draw already. Stored data is
    /// read first, and draws what it changes once it's here.
    pub(super) fn apply(&mut self, batch: Vec<Update>, tx: &mut Tx) -> bool {
        let mut draw = batch
            .iter()
            .any(|u| !matches!(u, Update::DataChanged | Update::Sent));
        let mut data_changed = false;
        for update in batch {
            match update {
                Update::Link(link) => {
                    self.portraits.set_online(link == Link::Online);
                    self.link = link;
                }
                Update::OnceAvailable(keys) => self.once = Rc::new(keys),
                Update::Call(call) => self.show_call(call, tx),
                Update::CallScreens(seq, screens) => self.show_call_screens(seq, screens),
                Update::CallSpeaking(seq, speaking) => self.show_speaking(seq, speaking),
                Update::MissedCall { chat, name, video } => self.notify_missed(chat, &name, video),
                Update::HistoryStored => {
                    if let Some(t) = self.thread.as_mut().filter(|t| t.reached_start) {
                        t.reached_start = false;
                        self.load_older();
                    }
                }
                Update::DataChanged => data_changed = true,
                Update::Notify(notices) => self.notify(notices, tx),
                Update::Sent => {
                    if self.settings.sent_sound {
                        crate::playback::tick();
                    }
                }
                Update::SecurityChanged(user, lid) => {
                    if self.settings.security_notifications {
                        let _ = self
                            .commands
                            .send(Command::Account(Request::SecurityChanged(user, lid)));
                    }
                }
                Update::Problem(problem) => self.problem = Some(problem.into()),
                Update::Invite(chat, link) => {
                    tx.copy(link.clone());
                    self.show_invite(chat, link, tx);
                }
                Update::CallLink(link) => self.show_call_link(link, tx),
                Update::Open(chat) => self.open_chat(chat, tx),
                Update::PluginCommands(commands, panels) => {
                    self.keys = keys::Keys::load(&commands);
                    self.plugins.commands = commands;
                    self.plugins.panels = panels;
                }
                Update::PluginCompose(entries) => self.set_compose_entries(entries, tx),
                Update::PluginPanel { plugin, panel } => self.show_plugin_panel(plugin, panel, tx),
                Update::PluginDraft(text) => {
                    if self.selected.is_some() && self.editing.is_none() {
                        self.set_by_us = Some(text.clone());
                        self.composer.set(&text);
                        tx.focus_when_shown(self.composer.key, false);
                    }
                }
                Update::PairCode(result) => {
                    self.phone.waiting = false;
                    self.phone.result = Some(result);
                }
                Update::Wiped => {
                    data_changed = false;
                    self.forget_account(tx);
                }
            }
        }
        if data_changed {
            if self.page == nav::Page::Starred {
                self.load_starred();
            }
            if self.page == nav::Page::Calls {
                self.load_calls();
            }
            self.reload_chats();
            self.refresh_thread();
            self.mentions_refresh();
            self.load_info();
            draw |= self.info.open;
        }
        draw
    }

    /// The next account uses the same window and database path. Drop
    /// cached results, editor undo history and pending work from this one.
    fn forget_account(&mut self, tx: &mut Tx) {
        self.account_generation += 1;
        self.link = Link::Starting;
        self.chats_refresh = Default::default();
        self.thread_refresh = Default::default();
        self.selected = None; // leave without saving a draft to the next account
        self.leave_chat();
        self.show_call(None, tx);
        self.end_check();
        self.close_plugins(tx);
        self.portraits.clear();
        self.pictures = Default::default();
        self.photo = None;
        self.once = Default::default();
        self.own_jid = None;
        self.own_name = None;
        self.chats.clear();
        self.channels.clear();
        self.inbox = Default::default();
        self.updates = Default::default();
        self.status = None;
        self.starred = Rc::default();
        self.history = Default::default();
        self.manager = Default::default();
        self.revealed.clear();
        self.drafts.clear();
        self.typing = None;
        self.set_by_us = None;
        self.composer = TextField::new("composer", "Type a message").multiline();
        self.smileys = Default::default();
        self.search = Default::default();
        self.picker = Default::default();
        self.emoji_tabs = Default::default();
        self.phone = Default::default();
        self.new_chat = Default::default();
        self.info = Default::default();
        self.prefs = Default::default();
        self.interactive = Default::default();
        self.shared = Default::default();
        self.flash = None;
        self.poll_form = None;
        self.compose_form = None;
        self.prompt = None;
        self.unlink_armed = false;
        self.page = Default::default();
        self.show_archived = false;
        self.chat_filter = Default::default();
        self.more_filters = false;
        tx.blur();
    }

    pub(super) fn reload_chats(&mut self) {
        if !self.chats_refresh.begin() {
            return;
        }
        let paths = self.paths.clone();
        self.reread(
            move || load(&paths),
            |this, loaded, _tx| this.finish_chats(loaded),
        );
    }

    fn finish_chats(&mut self, loaded: Option<Loaded>) -> bool {
        if self.chats_refresh.end() {
            self.reload_chats();
        }
        // Keep what's showing on a failed read.
        loaded.is_some_and(|loaded| self.show_chats(loaded))
    }

    /// Returns whether anything is different.
    pub(super) fn show_chats(&mut self, loaded: Loaded) -> bool {
        let chats_changed = self.chats != loaded.chats;
        let channels_changed = self.channels != loaded.channels;
        let same = !chats_changed
            && !channels_changed
            && self.own_jid == loaded.own_jid
            && self.own_name == loaded.own_name
            && self.updates.posters == loaded.posters
            && *self.info.contact.blocked == loaded.blocked;
        if same {
            return false;
        }
        // Status, channels and account settings update independently.
        // Keep the row index and badges when the chat list hasn't changed.
        if chats_changed {
            self.chats = loaded.chats;
            self.rebuild_inbox();
        }
        if channels_changed {
            self.channels = loaded.channels;
        }
        if chats_changed || channels_changed {
            self.name_thread();
        }
        self.own_jid = loaded.own_jid;
        self.own_name = loaded.own_name;
        self.updates.posters = loaded.posters;
        self.info.contact.blocked = Rc::new(loaded.blocked);
        true
    }

    /// The open chat may have been renamed, or named at last.
    fn name_thread(&mut self) {
        if let Some(thread) = self.thread.as_mut()
            && let Some(chat) = self
                .inbox
                .selected
                .and_then(|ix| self.chats.get(ix))
                .filter(|c| c.jid == thread.jid)
                .or_else(|| self.channels.iter().find(|c| c.jid == thread.jid))
            && *thread.name != *chat.name
        {
            thread.name = chat.name.clone().into();
        }
    }

    pub(super) fn rebuild_inbox(&mut self) {
        self.inbox.rebuild(
            &self.chats,
            self.selected.as_deref(),
            self.show_archived,
            self.chat_filter,
        );
    }

    pub(super) fn inbox_len(&self) -> usize {
        if self.page == nav::Page::Updates {
            self.channels.len()
        } else {
            self.inbox.rows.len()
        }
    }

    pub(super) fn inbox_chat(&self, index: usize) -> Option<&ChatSummary> {
        if self.page == nav::Page::Updates {
            self.channels.get(index)
        } else {
            self.chats.get(*self.inbox.rows.get(index)?)
        }
    }

    pub(super) fn toggle_archive(&mut self, tx: &mut Tx) {
        self.navigate(nav::Page::Chats, !self.show_archived, tx);
    }

    pub fn open_chat(&mut self, jid: String, tx: &mut Tx) {
        if self.selected.as_deref() == Some(jid.as_str()) {
            return;
        }
        if updates::is_channel(&jid) {
            let _ = self
                .commands
                .send(Command::OpenChannel { chat: jid.clone() });
        }
        self.open_chat_at(jid, None, tx);
    }

    pub(super) fn close_chat(&mut self, tx: &mut Tx) {
        self.leave_chat();
        tx.blur();
    }

    /// Put away the open chat, keeping the keyboard where it is.
    fn leave_chat(&mut self) {
        // Keep what was typed in the chat we're leaving.
        if let Some(previous) = self.selected.clone()
            && self.editing.is_none()
        {
            let text = self.composer.text().to_owned();
            self.save_draft(&previous, &text);
        }
        self.selected = None;
        self.opening = None;
        self.arrival = None;
        self.thread = None;
        self.selecting = None;
        self.popup = None;
        self.mentions = Default::default();
        // Who's blocked belongs to the account, not to this chat.
        let blocked = std::mem::take(&mut self.info.contact.blocked);
        self.info = Default::default();
        self.info.contact.blocked = blocked;
        self.close_media();
        self.pictures.leave_chat();
        self.replying_to = None;
        self.editing = None;
        self.problem = None;
        self.highlight = None;
        self.draft_seq += 1;
    }

    /// Open a chat at its newest message, or around `at` (row, time).
    pub(super) fn open_chat_at(&mut self, jid: String, at: Option<(i64, i64)>, tx: &mut Tx) {
        if self.selected.as_deref() != Some(jid.as_str()) {
            self.stop_typing();
        }
        if let Some((row, _)) = at
            && let Some(thread) = self.thread.as_mut().filter(|t| t.jid == jid)
            && media::visible_row(&thread.messages, row).is_some()
        {
            thread.quote_jump = None;
            self.highlight = Some(row);
            self.scroll_to_message(row, tx);
            return;
        }
        self.leave_chat();
        self.highlight = at.map(|(row, _)| row);
        self.inbox.selected = self.chats.iter().position(|c| c.jid == jid);
        self.selected = Some(jid.clone());
        let group = jid.ends_with("@g.us").then(|| jid.clone());
        self.restore_draft(&jid, tx);
        if self.selected_chat().is_some_and(|c| c.unread > 0) {
            let _ = self.commands.send(Command::MarkRead { chat: jid.clone() });
        }
        let paths = self.paths.clone();
        let chat = jid.clone();
        self.opening = self.first_page(
            tx,
            move || {
                read(&paths, |s| {
                    // Read before the messages, so a change in between
                    // only means one more reload.
                    let version = s.thread_version(&chat).ok();
                    let messages = match at {
                        None => s.messages(&chat, None, PAGE)?,
                        // Some context above the target, then on to the newest.
                        Some((row, ts)) => {
                            let mut m = s.messages(&chat, Some((ts, row)), 20)?;
                            m.extend(s.messages_from(&chat, (ts, row))?);
                            m
                        }
                    };
                    let pinned = s.pinned(&chat, chrono::Utc::now().timestamp())?;
                    let security = s.security_changes(&chat)?;
                    Ok((s.chat_name(&chat)?, messages, version, pinned, security))
                })
                .unwrap_or_default()
            },
            move |this, (name, messages, version, pinned, security), tx| {
                this.opening = None;
                this.thread = Some(Thread {
                    reached_start: at.is_none() && messages.len() < PAGE,
                    jid,
                    name: name.into(),
                    messages: Rc::new(messages),
                    at_bottom: true,
                    quote_jump: None,
                    loading_older: false,
                    phone: None,
                    asked: false,
                    version,
                    pinned,
                    security,
                });
                this.name_thread();
                if let Some((row, _)) = at {
                    this.scroll_to_message(row, tx);
                }
                // Changes stored while this was read found no chat to reload.
                this.refresh_thread();
            },
        );
        // Let the page take the reader before a large member list.
        if let Some(chat) = group {
            self.mentions_open(&chat);
        }
    }

    /// Bring a message of the open chat to the top and tint it for a moment.
    pub(super) fn scroll_to_message(&mut self, row: i64, tx: &mut Tx) {
        let Some(thread) = self.thread.as_mut() else {
            return;
        };
        let Some(ix) = media::visible_row(&thread.messages, row) else {
            return;
        };
        let row = thread.messages[ix].row;
        thread.at_bottom = false;
        tx.release_stick_bottom(thread_key(&thread.jid));
        tx.scroll_key_to(message_key(row), 0.);
        self.flash = Some(row);
        self.after(Duration::from_millis(1600), move |this, _| {
            if this.flash == Some(row) {
                this.flash = None;
            }
        })
        .detach();
    }

    pub(super) fn jump_to_quote(&mut self, reply: i64, _tx: &mut Tx) {
        let Some(thread) = &self.thread else {
            return;
        };
        let Some(first) = thread.messages.first() else {
            return;
        };
        let mut before = (first.ts, first.row);
        let jid = thread.jid.clone();
        let paths = self.paths.clone();
        let task = self.work(
            move || {
                read(&paths, |s| {
                    let Some((chat, row, ts)) = s.quoted_location(&jid, reply)? else {
                        return Ok(None);
                    };
                    let mut pages = Vec::new();
                    // A private reply: the quoted message is in its group.
                    if chat != jid {
                        return Ok(Some((Some((chat, ts)), row, pages)));
                    }
                    while (ts, row) < before {
                        let page = s.messages(&jid, Some(before), PAGE)?;
                        let Some(first) = page.first() else { break };
                        before = (first.ts, first.row);
                        pages.push(page);
                    }
                    Ok(Some((None, row, pages)))
                })
            },
            |this, result, tx| {
                if let Ok(Some((Some((chat, ts)), row, _))) = result {
                    this.open_chat_at(chat, Some((row, ts)), tx);
                    return;
                }
                let Some(thread) = &mut this.thread else {
                    return;
                };
                let Ok(Some((_, row, pages))) = result else {
                    this.problem = Some("Original message unavailable".into());
                    return;
                };
                if let Some(first) = thread.messages.first() {
                    // Scrolling may have loaded part of this range meanwhile.
                    let boundary = (first.ts, first.row);
                    let older: Vec<_> = pages
                        .into_iter()
                        .rev()
                        .flatten()
                        .take_while(|m| (m.ts, m.row) < boundary)
                        .collect();
                    if !older.is_empty() {
                        Rc::make_mut(&mut thread.messages).splice(0..0, older);
                    }
                }
                if media::visible_row(&thread.messages, row).is_some() {
                    this.scroll_to_message(row, tx);
                } else {
                    this.problem = Some("Original message unavailable".into());
                }
            },
        );
        // A new jump or a chat switch drops this task. Keep the current
        // thread, including unsent text, attachments and the info panel.
        if let Some(thread) = &mut self.thread {
            thread.quote_jump = Some(task);
        }
    }

    /// Load the page before the oldest loaded message and insert it above,
    /// keeping the reader's position.
    pub(super) fn load_older(&mut self) {
        let Some(thread) = self.thread.as_mut() else {
            return;
        };
        if thread.loading_older {
            return;
        }
        if thread.reached_start {
            if !thread.asked && self.link == Link::Online {
                self.request_history();
            }
            return;
        }
        let Some(first) = thread.messages.first() else {
            return;
        };
        thread.loading_older = true;
        let before = (first.ts, first.row);
        let jid = thread.jid.clone();
        let chat = jid.clone();
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.messages(&chat, Some(before), PAGE)).unwrap_or_default(),
            move |this, older, _tx| {
                let Some(thread) = this.thread.as_mut().filter(|t| t.jid == jid) else {
                    return;
                };
                thread.loading_older = false;
                if thread.messages.first().map(|m| (m.ts, m.row)) != Some(before) {
                    return;
                }
                if !older.is_empty() {
                    thread.phone = None;
                    thread.asked = false;
                }
                thread.reached_start = older.len() < PAGE;
                let n = older.len();
                log::debug!(
                    "loaded {n} older messages ({} in view)",
                    thread.messages.len() + n
                );
                Rc::make_mut(&mut thread.messages).splice(0..0, older);
            },
        )
        .detach();
    }

    /// Ask the phone for messages older than the ones stored.
    pub(super) fn ask_phone(&mut self, _tx: &mut Tx) {
        self.request_history();
    }

    /// A successful request only means the phone was asked. The page
    /// arrives later in a normal history sync. Never poll the phone.
    fn request_history(&mut self) {
        let Some(t) = self.thread.as_mut() else {
            return;
        };
        if t.phone.is_some() || !t.reached_start || t.loading_older {
            return;
        }
        // The oldest real message: our own call lines mean nothing to
        // the phone.
        let real = |m: &&Message| !m.msg_id.starts_with(crate::calls::RECORD_ID);
        let Some(m) = t.messages.iter().find(real) else {
            return;
        };
        let (reply, ack) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::Older {
            chat: t.jid.clone(),
            id: m.msg_id.clone(),
            from_me: m.from_me,
            ts: m.ts,
            reply,
        });
        t.asked = true;
        let task = self.wait(
            async move {
                let timer = tokio::time::sleep(Duration::from_secs(30));
                let sent = async {
                    if ack.await == Ok(true) {
                        std::future::pending::<()>().await
                    }
                };
                let _ = futures::future::select(Box::pin(sent), Box::pin(timer)).await;
            },
            |this, (), _tx| {
                if let Some(t) = &mut this.thread {
                    t.phone = None;
                }
            },
        );
        if let Some(t) = self.thread.as_mut() {
            t.phone = Some(task);
        }
    }

    /// Reload the open thread's loaded range plus anything newer.
    pub(super) fn refresh_thread(&mut self) {
        let Some(thread) = self.thread.as_ref() else {
            return;
        };
        if !self.thread_refresh.begin() {
            return;
        }
        let jid = thread.jid.clone();
        let chat = jid.clone();
        let from = thread.messages.first().map(|m| (m.ts, m.row));
        let known = thread.version;
        let paths = self.paths.clone();
        self.reread(
            move || {
                read(&paths, |s| {
                    // Most changes are to other chats: skip the reload.
                    let version = s.thread_version(&chat).ok();
                    if version.is_some() && version == known {
                        return Ok(None);
                    }
                    let messages = match from {
                        Some(from) => s.messages_from(&chat, from)?,
                        None => s.messages(&chat, None, PAGE)?,
                    };
                    let pinned = s.pinned(&chat, chrono::Utc::now().timestamp())?;
                    let security = s.security_changes(&chat)?;
                    Ok(Some((messages, version, pinned, security)))
                })
            },
            move |this, fresh, tx| {
                if this.thread_refresh.end() {
                    this.refresh_thread();
                }
                let Some(Some((fresh, version, pinned, security))) = fresh else {
                    return false;
                };
                let Some(thread) = this.thread.as_mut().filter(|t| t.jid == jid) else {
                    return false;
                };
                if thread.messages.first().map(|m| (m.ts, m.row)) != from {
                    this.refresh_thread();
                    return false;
                }
                let around = thread.pinned != pinned || thread.security != security;
                thread.version = version;
                thread.pinned = pinned;
                thread.security = security;
                if *thread.messages == fresh {
                    return around;
                }
                if this.viewer.as_ref().is_some_and(|viewer| {
                    viewer.still_present(&thread.messages) && !viewer.still_present(&fresh)
                }) {
                    this.viewer = None;
                    tx.focus_when_shown(this.composer.key, false);
                }
                let removed = |key: &MediaKey| {
                    if !thread.messages.iter().any(|m| m.row == key.row) {
                        return false;
                    }
                    !fresh.iter().any(|m| {
                        m.row == key.row && m.kind != Kind::Deleted && m.media_key() == *key
                    })
                };
                if this.active.as_ref().is_some_and(|a| removed(&a.key)) {
                    this.active = None;
                }
                if this.video.as_ref().is_some_and(|(key, _)| removed(key)) {
                    this.video = None;
                }
                // Only animate the new tail of an open conversation. A history
                // page, receipt, reaction or edit must not replay an entrance.
                if thread.at_bottom
                    && !this.reduced_motion.get()
                    && let Some(last) = fresh.last()
                    && thread
                        .messages
                        .last()
                        .is_none_or(|old| (old.ts, old.row) < (last.ts, last.row))
                    && !thread.messages.iter().any(|old| old.row == last.row)
                {
                    this.arrival = Some((last.row, std::time::Instant::now()));
                }
                thread.messages = Rc::new(fresh);
                true
            },
        );
    }

    pub(super) fn send(&mut self, text: String, tx: &mut Tx) {
        if let Some(chat) = self.selected.clone() {
            if matches!(self.attachment, Some(attach::Draft::Ready { .. })) {
                self.send_attachment(Some(text), tx);
                return;
            }
            self.attachment = None;
            // The message itself ends "typing" on the other side.
            self.typing = None;
            // Replying means the chat has been read.
            let _ = self.commands.send(Command::MarkRead { chat: chat.clone() });
            self.problem = None;
            let text = self.outgoing(text);
            let text = self.mentions_encode(text);
            if let Some(m) = self.editing.take() {
                if Some(text.as_str()) != m.body.as_deref() {
                    let _ = self.commands.send(Command::Edit { row: m.row, text });
                }
                self.restore_draft(&chat, tx);
                return;
            }
            self.save_draft(&chat, "");
            let reply_to = self.replying_to.take().map(|m| m.row);
            let _ = self.commands.send(Command::SendText {
                chat,
                text,
                reply_to,
            });
        }
    }

    /// The text as it goes out: a smiley at its end becomes its emoji.
    pub(super) fn outgoing(&mut self, text: String) -> String {
        if !self.settings.emoji_text {
            return text;
        }
        let original = self.editing.as_ref().and_then(|m| m.body.as_deref());
        self.smileys.sending(text, original)
    }

    /// Reply to the message in this row of the open chat.
    pub(super) fn reply_to_row(&mut self, row: i64, tx: &mut Tx) {
        let message = self
            .thread
            .as_ref()
            .and_then(|t| t.messages.iter().find(|m| m.row == row).cloned());
        if let Some(message) = message {
            self.start_reply(message, tx);
        }
    }

    pub(super) fn start_reply(&mut self, message: Message, tx: &mut Tx) {
        if self.attachment.is_some() {
            return;
        }
        self.leave_edit(tx);
        self.replying_to = Some(message);
        tx.focus_when_shown(self.composer.key, false);
    }

    /// Drop the search under way, and end what it is reading. It must come
    /// before the next one is started, which would be ended as well.
    fn stop_search(&mut self) {
        if self.search.task.take().is_some() {
            stop_reading_aside();
        }
    }

    /// What's typed changed: search for it, once the typing pauses.
    pub(super) fn run_search(&mut self, query: SharedString) {
        self.stop_search();
        self.search.query = query.clone();
        self.search.contacts.clear();
        self.search.more = false;
        self.search.pending = !query.trim().is_empty();
        if !self.search.pending {
            self.search.hits = Rc::default();
            return;
        }
        self.search.task = Some(self.after(TYPING_PAUSE, |this, _| this.find(None)));
    }

    /// The next page of messages found, once the end of this one is near.
    pub(super) fn find_more(&mut self) {
        if self.search.more && self.search.task.is_none() {
            let last = self.search.hits.last().map(|h| (h.ts, h.row));
            self.find(last);
        }
    }

    /// Read a page of what matches, from the newest or `before` one.
    fn find(&mut self, before: Option<(i64, i64)>) {
        let paths = self.paths.clone();
        let query = self.search.query.clone();
        let scope = self.search.scope.as_ref().map(|(jid, _)| jid.clone());
        self.search.task = Some(self.work(
            move || {
                read_aside(&paths, |s| {
                    let contacts = if scope.is_none() && before.is_none() {
                        s.new_contacts(&query, 20)?
                    } else {
                        Vec::new()
                    };
                    let hits = s.search(&query, scope.as_deref(), before, FOUND)?;
                    Ok((hits, contacts))
                })
            },
            move |this, found, _tx| {
                this.search.task = None;
                this.search.pending = false;
                let (hits, contacts) = match found {
                    Ok(found) => found,
                    Err(e) => {
                        log::warn!("search failed: {e:#}");
                        return;
                    }
                };
                this.search.more = hits.len() == FOUND;
                if before.is_some() {
                    Rc::make_mut(&mut this.search.hits).extend(hits);
                } else {
                    this.search.hits = Rc::new(hits);
                    this.search.contacts = contacts;
                }
            },
        ));
    }

    pub(super) fn clear_search(&mut self, _tx: &mut Tx) {
        self.search.scope = None;
        self.search.input.set("");
    }

    /// Search only the open chat (or with `None`, every chat again).
    pub(super) fn scope_search(&mut self, chat: Option<(String, SharedString)>, tx: &mut Tx) {
        self.plugins.open = false;
        self.page = nav::Page::Chats;
        self.rebuild_inbox();
        self.search.scope = chat;
        tx.focus_when_shown(self.search.input.key, false);
        let query = self.search.query.clone();
        self.run_search(query);
    }

    pub(super) fn search_open_chat(&mut self, tx: &mut Tx) {
        let chat = self
            .selected_chat()
            .map(|c| (c.jid.clone(), SharedString::from(c.name.clone())));
        self.scope_search(chat, tx);
    }

    /// Save a chat's unsent text, if it changed.
    pub(super) fn save_draft(&mut self, chat: &str, text: &str) {
        let text = text.trim_end();
        if self.draft_of(chat) == text {
            return;
        }
        self.drafts.insert(chat.to_owned(), text.to_owned());
        let _ = self.commands.send(Command::SaveDraft {
            chat: chat.to_owned(),
            text: text.to_owned(),
        });
    }

    pub(super) fn draft_of(&self, chat: &str) -> &str {
        match self.drafts.get(chat) {
            Some(text) => text,
            None => self
                .selected_chat()
                .filter(|c| c.jid == chat)
                .or_else(|| self.chats.iter().find(|c| c.jid == chat))
                .and_then(|c| c.draft.as_deref())
                .unwrap_or(""),
        }
    }

    /// Put a chat's draft (or nothing) in the message box.
    pub(super) fn restore_draft(&mut self, chat: &str, _tx: &mut Tx) {
        let text = self.draft_of(chat).to_owned();
        self.set_by_us = Some(text.clone());
        self.composer.set(&text);
    }

    /// Save the draft once typing pauses, so it survives closing wasabi.
    pub(super) fn composer_changed(&mut self, text: String, tx: &mut Tx) {
        self.mentions_typed(&text, tx);
        let ours = self.set_by_us.take().is_some_and(|t| t == text);
        let Some(chat) = self.selected.clone() else {
            return;
        };
        if self.editing.is_some() {
            return;
        }
        if !ours {
            self.typed(&chat, !text.trim().is_empty(), tx);
        }
        self.draft_seq += 1;
        let seq = self.draft_seq;
        self.after(Duration::from_millis(1500), move |this, _| {
            if this.draft_seq == seq && this.selected.as_deref() == Some(chat.as_str()) {
                this.save_draft(&chat, &text);
            }
        })
        .detach();
    }

    /// Tell the chat we're typing, and that we stopped once the keys go
    /// quiet or the box is emptied.
    fn typed(&mut self, chat: &str, has_text: bool, _tx: &mut Tx) {
        if !has_text {
            self.stop_typing();
            return;
        }
        if self.typing.as_ref().is_some_and(|(c, _)| c != chat) {
            self.stop_typing();
        }
        // WhatsApp forgets "typing" after a while; say it again now and then.
        let fresh = self
            .typing
            .as_ref()
            .is_some_and(|(_, at)| at.elapsed() < Duration::from_secs(10));
        if !fresh {
            let _ = self.commands.send(Command::Typing {
                chat: chat.to_owned(),
                on: true,
            });
            self.typing = Some((chat.to_owned(), std::time::Instant::now()));
        }
        self.typing_seq += 1;
        let seq = self.typing_seq;
        self.after(Duration::from_secs(3), move |this, _| {
            if this.typing_seq == seq {
                this.stop_typing();
            }
        })
        .detach();
    }

    pub(crate) fn stop_typing(&mut self) {
        if let Some((chat, _)) = self.typing.take() {
            let _ = self.commands.send(Command::Typing { chat, on: false });
        }
    }

    pub(super) fn start_edit(&mut self, message: Message, tx: &mut Tx) {
        if self.attachment.is_some() {
            return;
        }
        // Whatever was being typed comes back after the edit.
        if self.editing.is_none()
            && let Some(chat) = self.selected.clone()
        {
            let text = self.composer.text().to_owned();
            self.save_draft(&chat, &text);
        }
        let text = message.body.clone().unwrap_or_default();
        self.composer.set(&text);
        self.replying_to = None;
        self.editing = Some(message);
        tx.focus_when_shown(self.composer.key, false);
    }

    /// Leave replying or editing; after an edit the draft comes back.
    pub(super) fn cancel_compose(&mut self, tx: &mut Tx) {
        self.replying_to = None;
        self.leave_edit(tx);
    }

    pub(super) fn leave_edit(&mut self, tx: &mut Tx) {
        if self.editing.take().is_some()
            && let Some(chat) = self.selected.clone()
        {
            self.restore_draft(&chat, tx);
        }
    }

    /// Show the notifications wanted, leaving out what is being looked at.
    fn notify(&mut self, mut notices: Vec<crate::store::Notice>, _tx: &mut Tx) {
        let mut open = Vec::new();
        if self.focused {
            open.extend(self.selected.as_deref());
            if self.page == nav::Page::Updates {
                open.push(crate::store::STATUS);
            }
        }
        let s = &self.settings;
        notify::wanted(&mut notices, s, &open);
        let shown = notify::compose(&notices, s.notification_preview);
        log::debug!(
            "{} new message(s) to notify about, {} notification(s)",
            notices.len(),
            shown.len()
        );
        // Several at once make one sound.
        for (i, shown) in shown.into_iter().enumerate() {
            let sound = s.notification_sound && i == 0;
            notify::show(shown, sound, self.opener.clone());
        }
    }

    fn notify_missed(&mut self, chat: String, name: &str, video: bool) {
        let looking = self.focused && self.selected.as_deref() == Some(chat.as_str());
        if !self.settings.notifications || looking {
            return;
        }
        let what = if video {
            "Missed video call"
        } else {
            "Missed voice call"
        };
        let (title, body) = notify::call(name, what, self.settings.notification_preview);
        let shown = notify::Shown {
            title,
            body,
            open_chat: Some(chat),
        };
        notify::show(shown, self.settings.notification_sound, self.opener.clone());
    }

    /// One made-up notification, shown the way real ones are.
    pub(super) fn test_notification(&self) {
        let sound = self.settings.notification_sound;
        notify::show(notify::test(), sound, self.opener.clone());
    }

    /// The Updates page, as from a Status notification.
    pub fn show_updates(&mut self, tx: &mut Tx) {
        self.navigate(nav::Page::Updates, false, tx);
    }

    pub(super) fn request_pair_code(&mut self, text: &str) {
        match phone_digits(text) {
            Some(number) => {
                self.phone.waiting = true;
                self.phone.result = None;
                let _ = self.commands.send(Command::PairPhone { number });
            }
            None => {
                self.phone.result = Some(Err(
                    "That doesn't look like a phone number. Include the country code, \
                     like +91 98765 43210."
                        .to_owned(),
                ))
            }
        }
    }

    /// Whether closing the window leaves wasabi running in the tray.
    pub fn keeps_running_when_closed(&self) -> bool {
        self.has_tray && self.settings.close_to_tray
    }

    #[cfg(target_os = "macos")]
    pub fn end_calls(&self) {
        crate::wa::hang_up(&self.commands);
    }

    /// A slow or absent tray must never leave a hidden, unreachable window.
    pub fn set_tray_available(&mut self, available: bool) {
        self.has_tray = available;
    }

    pub(super) fn toggle_close_to_tray(&mut self, _tx: &mut Tx) {
        self.settings.close_to_tray = !self.settings.close_to_tray;
        if let Err(e) = self.settings.save() {
            log::warn!("could not save settings: {e:#}");
        }
    }

    pub(super) fn unlink(&mut self, _tx: &mut Tx) {
        if !self.unlink_armed {
            self.unlink_armed = true;
        } else {
            self.unlink_armed = false;
            let _ = self.commands.send(Command::Logout);
        }
    }

    pub(super) fn cancel(&mut self, tx: &mut Tx) {
        if self.picker.mode.is_none() && self.minimize_call(tx) {
        } else if self.photo.is_some() {
            self.close_photo(tx);
        } else if self.interactive.choosing() {
            self.close_list(tx);
        } else if self.shared.open() {
            self.close_contacts(tx);
        } else if self.prompt.is_some() {
            self.close_prompt(tx);
        } else if self.poll_form.is_some() {
            self.close_poll(tx);
        } else if self.composing() {
            self.close_compose(tx);
        } else if self.picker.mode.is_some() {
            self.close_picker(tx);
        } else if self.viewer.is_some() && self.popup.is_some() {
            self.dismiss_popup(tx);
        } else if self.status.take().is_some() || self.viewer.take().is_some() {
            self.focus_main(tx);
        } else if self.popup.as_ref().is_some_and(popup::Popup::active) {
            self.dismiss_popup(tx);
        } else if self.selecting.is_some() {
            self.stop_selecting(tx);
        } else if self.info.open {
            self.back_from_info(tx);
        } else if self.plugins.open {
            self.close_plugins(tx);
        } else if self.settings_back(tx) {
        } else if self.page != nav::Page::Chats {
            self.navigate(nav::Page::Chats, false, tx);
        } else if self.attachment.take().is_some() {
            self.focus_main(tx);
        } else if self.replying_to.is_some() || self.editing.is_some() {
            self.cancel_compose(tx);
        } else if !self.search.query.is_empty() || self.search.scope.is_some() {
            self.clear_search(tx);
        } else if self.more_filters {
            self.more_filters = false;
        } else if self.selected.is_some() {
            self.close_chat(tx);
        }
    }

    /// Reapply the theme when its file changes, and restart plugins when
    /// one is added, changed or removed.
    pub(super) fn watch_config(&self) {
        let (mut watcher, mut changes) = match crate::watch::watch(&crate::plugins::config_dir()) {
            Ok(w) => w,
            Err(e) => {
                log::warn!("config changes won't show until restart: {e}");
                return;
            }
        };
        let theme_file = theme::path();
        // A theme kept elsewhere and linked in: watch where it really is.
        let theme_real = theme_file.canonicalize().ok().filter(|r| *r != theme_file);
        if let Some(dir) = theme_real.as_deref().and_then(std::path::Path::parent) {
            use ::notify::Watcher as _;
            if let Err(e) = watcher.watch(dir, ::notify::RecursiveMode::NonRecursive) {
                log::warn!("watching the linked theme: {e}");
            }
        }
        let plugins = crate::plugins::plugins_dir();
        let app = self.app.clone();
        background().spawn(async move {
            let _watcher = watcher;
            while let Some(first) = changes.next().await {
                // Saves and copies come in bursts: let them finish first.
                tokio::time::sleep(Duration::from_millis(300)).await;
                let mut paths = vec![first];
                while let Ok(path) = changes.try_recv() {
                    paths.push(path);
                }
                let theme_changed = paths
                    .iter()
                    .any(|p| *p == theme_file || theme_real.as_ref() == Some(p));
                let plugins_changed = paths.iter().any(|p| p.starts_with(&plugins));
                app.update(move |this, _tx| {
                    if theme_changed {
                        this.set_theme(theme::load(
                            this.dark(),
                            this.settings.theme_preset.as_deref(),
                        ));
                    }
                    if plugins_changed {
                        crate::plugins::request(crate::plugins::Request::Reload);
                        this.refresh_plugins();
                    }
                });
            }
        });
    }

    pub(super) fn set_theme(&mut self, palette: theme::Palette) {
        if palette != theme::current() {
            theme::apply(palette);
        }
    }

    /// Open a chat ready to type, as from a notification's Reply.
    pub fn reply_to_chat(&mut self, chat: String, tx: &mut Tx) {
        self.open_chat(chat, tx);
        tx.focus_when_shown(self.composer.key, false);
    }

    /// Open the chat `by` places down (or up) the list from the open one.
    pub(super) fn step_chat(&mut self, by: isize, tx: &mut Tx) {
        let here = self.selected.as_deref().and_then(|jid| {
            if self.page == nav::Page::Updates {
                self.channels.iter().position(|c| c.jid == jid)
            } else {
                // Filtering preserves the snapshot's order.
                self.inbox.rows.binary_search(&self.inbox.selected?).ok()
            }
        });
        let next = match here {
            Some(ix) => ix
                .checked_add_signed(by)
                .filter(|&ix| ix < self.inbox_len()),
            None => (self.inbox_len() > 0).then_some(0),
        };
        if let Some(chat) = next
            .and_then(|ix| self.inbox_chat(ix))
            .map(|c| c.jid.clone())
        {
            self.open_chat(chat, tx);
            tx.focus_when_shown(self.composer.key, false);
        }
    }

    /// Pin, mute, archive or mark unread the open chat.
    pub(super) fn act_on_open_chat(
        &mut self,
        action: impl FnOnce(&ChatSummary) -> crate::wa::ChatAction,
    ) {
        if let Some(chat) = self.selected_chat() {
            let command = Command::ChatAction {
                chat: chat.jid.clone(),
                action: action(chat),
            };
            let _ = self.commands.send(command);
        }
    }

    pub(super) fn selected_chat(&self) -> Option<&ChatSummary> {
        let jid = self.selected.as_deref()?;
        self.chats
            .get(self.inbox.selected?)
            .filter(|c| c.jid == jid)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inbox_keeps_order_and_counts_chats_across_filters_and_reloads() {
        let mut chats = (0..6)
            .map(|ix| ChatSummary {
                jid: ix.to_string(),
                archived: ix >= 4,
                unread: if ix % 2 == 0 { 7 } else { 0 },
                favorite: ix > 0,
                ..Default::default()
            })
            .collect::<Vec<_>>();
        let mut inbox = Inbox::default();
        inbox.rebuild(&chats, Some("3"), false, nav::Filter::Unread);
        assert_eq!(inbox.rows, [0, 2]);
        assert_eq!(inbox.selected, Some(3));
        assert_eq!(
            (inbox.unread, inbox.favourites, inbox.archived),
            (2, 1, Some(1))
        );

        chats.reverse();
        chats[1].unread = 0;
        inbox.rebuild(&chats, Some("3"), true, nav::Filter::All);
        assert_eq!(inbox.rows, [0, 1]);
        assert_eq!(inbox.selected, Some(2));
        assert_eq!(inbox.archived, Some(0));

        chats.drain(..3);
        inbox.rebuild(&chats, Some("3"), false, nav::Filter::Favourites);
        assert_eq!(inbox.rows, [0, 1]);
        assert_eq!(inbox.selected, None);
        assert_eq!(inbox.archived, None);
    }

    fn test_app(dir: &std::path::Path) -> rune::App<Wasabi> {
        let spec = rune::AppSpec::without_init("test", (800., 600.), |_: &Wasabi, _| el());
        let handle = Rc::new(std::cell::OnceCell::<rune::AppHandle<Wasabi>>::new());
        let slot = handle.clone();
        let paths = Paths {
            account: dir.join("account"),
            wa_db: dir.join("whatsapp.db"),
            app_db: dir.join("wasabi.db"),
            root: dir.to_owned(),
        };
        let app = rune::App::new_with(spec, move || {
            Wasabi::empty(
                slot.get().unwrap().clone(),
                paths,
                tokio::sync::mpsc::unbounded_channel().0,
                Settings::default(),
                futures::channel::mpsc::unbounded().0,
            )
        });
        let _ = handle.set(app.handle());
        app
    }

    #[test]
    fn closing_only_hides_the_window_while_the_tray_is_available() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());
        let mut rt = app.headless_runtime((800., 600.), rune::Env::new(false, 1.));
        rt.update(|state, _| {
            assert!(!state.keeps_running_when_closed());
            state.set_tray_available(true);
            assert!(state.keeps_running_when_closed());
            state.set_tray_available(false);
            assert!(!state.keeps_running_when_closed());
            state.settings.close_to_tray = false;
            state.set_tray_available(true);
            assert!(!state.keeps_running_when_closed());
        });
    }

    #[test]
    fn slow_page_yields_to_the_window_and_only_the_latest_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());
        let mut rt = app.headless_runtime((800., 600.), rune::Env::new(false, 1.));
        let (seen, results) = std::sync::mpsc::channel();
        let mut gates = Vec::new();
        for page in [1, 2] {
            let (release, gate) = std::sync::mpsc::channel();
            gates.push(release);
            let seen = seen.clone();
            rt.update(move |state, tx| {
                state.opening = state.first_page(
                    tx,
                    move || {
                        gate.recv_timeout(Duration::from_secs(5)).unwrap();
                        page
                    },
                    move |_, result, _| seen.send(result).unwrap(),
                );
                assert!(state.opening.is_some());
            });
        }
        // The cancelled worker may already have dropped its gate.
        let _ = gates[0].send(());
        gates[1].send(()).unwrap();
        drop(seen);
        let start = std::time::Instant::now();
        let mut delivered = Vec::new();
        loop {
            rt.frame(1. / 60.);
            match results.try_recv() {
                Ok(page) => delivered.push(page),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => break,
                Err(_) => std::thread::sleep(Duration::from_millis(1)),
            }
            assert!(start.elapsed() < Duration::from_secs(5));
        }
        assert_eq!(delivered, [2]);
    }

    #[test]
    fn startup_uses_ready_chats_and_unlink_resets_a_pending_read() {
        let dir = tempfile::tempdir().unwrap();
        let app = test_app(dir.path());
        let mut rt = app.headless_runtime((800., 600.), rune::Env::new(false, 1.));
        rt.update(|state, tx| {
            let snapshot = || {
                Some(Loaded {
                    chats: vec![ChatSummary {
                        jid: "old".into(),
                        ..Default::default()
                    }],
                    ..Default::default()
                })
            };
            let (sender, rx) = tokio::sync::oneshot::channel();
            assert!(sender.send(snapshot()).is_ok());
            InitialInbox(rx).show(state);
            assert_eq!(state.inbox_chat(0).unwrap().jid, "old");
            let mut update = snapshot().unwrap();
            update.channels.push(ChatSummary {
                jid: "news@newsletter".into(),
                ..Default::default()
            });
            let original = state.chats.as_ptr();
            assert!(state.show_chats(update));
            assert_eq!(state.chats.as_ptr(), original);
            state.page = nav::Page::Updates;
            assert_eq!(state.inbox_chat(0).unwrap().jid, "news@newsletter");
            state.page = nav::Page::Chats;
            assert_eq!(state.inbox_chat(0).unwrap().jid, "old");

            let (sender, rx) = tokio::sync::oneshot::channel();
            InitialInbox(rx).show(state);
            assert!(!state.chats_refresh.begin());
            let account = state.account_generation;
            state.apply(vec![Update::Wiped], tx);
            assert!(sender.send(snapshot()).is_ok());
            assert_ne!(account, state.account_generation);
            assert_eq!(state.inbox_len(), 0);
            assert!(state.chats_refresh.begin());
        });
        rt.frame(1. / 60.);
        rt.update(|state, _| assert_eq!(state.inbox_len(), 0));
    }
}
