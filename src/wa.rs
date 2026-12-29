//! The WhatsApp side: runs whatsapp-rust on its own Tokio runtime, turns its
//! events into store writes, and tells the UI what changed.
//!
//! This is the only module that sees whatsapp-rust types.

pub mod account;
#[cfg(test)]
mod alert_tests;
mod call;
mod channels;
pub mod compose;
mod contact;
mod details;
mod ears;
mod expiry;
mod files;
mod interactive;
mod media;
mod network;
mod portrait;
#[cfg(test)]
mod read_tests;
mod status;
mod sticker;
mod twins;
mod upload;
mod vcard;

pub use call::{CallCommand, Screens};
pub use details::{business_body, details};
pub use expiry::timer_of;
pub use portrait::FullPhotoError;
pub use sticker::{fresh_sticker, sticker_hash};
pub use twins::twin_of;
pub use vcard::summary as contact_summary;

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::channel::mpsc::UnboundedSender as UiSender;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use whatsapp_rust::prelude::*;
use whatsapp_rust::wacore::types::events::EventHandler;
use whatsapp_rust::wacore::types::presence::ReceiptType;
use whatsapp_rust::waproto::whatsapp as wa;

use crate::media::{LoadError, Preview};
use crate::model::{Kind, Link, MediaKey, Status};
use crate::paths::Paths;
use crate::settings::ChatColour;
use crate::store::{
    ForwardBody, ME, MessageTarget, NewMessage, NewQuote, Notice, OutQuote, Outgoing, PendingVote,
    PollSource, Store, Writer,
};

/// Requests from the UI.
#[derive(Debug)]
pub enum Command {
    Call(CallCommand),
    /// Whether the user is looking at wasabi: shown as online only then.
    Presence(bool),
    /// Started or stopped typing in this chat.
    Typing {
        chat: String,
        on: bool,
    },
    Portrait {
        address: String,
        reply: tokio::sync::oneshot::Sender<Option<Preview>>,
    },
    SendFiles {
        chat: String,
        files: Vec<crate::media::Attachment>,
        caption: Option<String>,
    },
    GetFile {
        key: MediaKey,
        kind: Kind,
        reply: files::Reply,
    },
    Played(MediaKey),
    /// Download this into the cache when there's time, so it opens at once.
    Prefetch {
        key: MediaKey,
        kind: Kind,
    },
    /// Auto-download of this kind was turned off.
    StopPrefetch(Kind),
    Older {
        chat: String,
        id: String,
        from_me: bool,
        ts: i64,
        reply: tokio::sync::oneshot::Sender<bool>,
    },
    /// Dropping the receiver cancels a load when the message leaves view.
    LoadMedia {
        key: MediaKey,
        fit: crate::media::Fit,
        /// The HD copy, where there is one and it loads.
        hd: bool,
        /// Download it if it isn't here; else show its small preview.
        fetch: bool,
        reply: tokio::sync::oneshot::Sender<Result<Preview, LoadError>>,
    },
    /// Fetch a full-size profile picture to show, keeping it in memory only.
    FullPhoto {
        address: String,
        reply: tokio::sync::oneshot::Sender<Result<Preview, FullPhotoError>>,
    },
    /// A contact's info is showing: reply with their About text, and read
    /// who is blocked again.
    ContactInfo {
        jid: String,
        reply: tokio::sync::oneshot::Sender<Option<String>>,
    },
    /// Block or unblock a contact.
    Block {
        jid: String,
        blocked: bool,
    },
    /// Set a chat's disappearing messages to this many seconds; 0 is off.
    SetTimer {
        chat: String,
        secs: u32,
    },
    /// Something the Settings page asks about our own account.
    Account(account::Request),
    /// Unlink this device and delete all local data.
    Logout,
    /// Send a text message to a chat, optionally as a reply to a stored message.
    SendText {
        chat: String,
        text: String,
        reply_to: Option<i64>,
    },
    /// Send a business message written in wasabi. `reply` says whether it
    /// was queued, so the form can keep what was typed if not.
    SendComposed {
        chat: String,
        draft: Box<crate::model::Composed>,
        reply: tokio::sync::oneshot::Sender<Result<(), String>>,
    },
    /// Share these people's names and numbers with a chat.
    SendContacts {
        chat: String,
        people: Vec<crate::store::Member>,
    },
    /// React to a stored message. An empty emoji takes our reaction back.
    React {
        row: i64,
        emoji: String,
    },
    /// Change the text of one of our messages.
    Edit {
        row: i64,
        text: String,
    },
    /// Delete a message, for everyone (ours only) or just for me.
    Delete {
        row: i64,
        for_everyone: bool,
    },
    /// Star or unstar a message, on every device.
    Star {
        row: i64,
        starred: bool,
    },
    /// Pin a message in its chat for everyone, for this many seconds (one
    /// day, seven or thirty), or unpin it with None.
    Pin {
        row: i64,
        secs: Option<u32>,
    },
    /// Pin, mute, archive or mark a chat unread, on every device.
    ChatAction {
        chat: String,
        action: ChatAction,
    },
    /// Ask a question with these options, one or many to choose.
    CreatePoll {
        chat: String,
        question: String,
        options: Vec<String>,
        multiple: bool,
    },
    /// Vote on the poll in this row: the options chosen, by number. None
    /// takes our vote back.
    Vote {
        row: i64,
        choices: Vec<usize>,
    },
    /// Change a group, or our place in it.
    Group {
        chat: String,
        act: GroupAct,
    },
    /// Start a group with only us in it, named so.
    CreateGroup {
        name: String,
    },
    /// Join the group behind an invite link.
    JoinGroup {
        link: String,
    },
    /// A plugin asked for a message to be shown differently.
    PluginShown {
        chat: String,
        sender: String,
        msg_id: String,
        plugin: String,
        shown: crate::plugins::Shown,
        /// The plugin was answering the message's deletion.
        deleted: bool,
    },
    /// Read the Channels followed and their latest posts.
    Channels,
    /// Fetch a channel's latest posts.
    OpenChannel {
        chat: String,
    },
    /// Who a Status post would reach, described for the post form.
    StatusAudience {
        reply: tokio::sync::oneshot::Sender<Result<String, String>>,
    },
    /// Post text to Status, or a photo or video with `text` under it, to the
    /// audience set on the phone.
    PostStatus {
        text: String,
        file: Option<Box<crate::media::StatusFile>>,
    },
    /// Follow the channel behind an invite link.
    FollowChannel {
        link: String,
    },
    UnfollowChannel {
        chat: String,
    },
    /// Delete our own Status post, for everyone it went to.
    DeleteStatus {
        id: String,
    },
    /// Status posts up to `ts` from this sender were viewed.
    StatusSeen {
        sender: String,
        ts: i64,
    },
    /// Refresh a group's member list, for mentions.
    LoadMembers {
        chat: String,
    },
    /// Send a sticker from history to a chat, as a new sticker.
    SendSticker {
        row: i64,
        chat: String,
    },
    /// Send a stored message on to another chat.
    Forward {
        row: i64,
        chat: String,
    },
    /// Keep a chat's unsent text (empty text drops it).
    SaveDraft {
        chat: String,
        text: String,
    },
    /// Give a chat its own background; None is that of the other chats.
    SetBackground {
        chat: String,
        colour: Option<ChatColour>,
    },
    /// Send a failed or unknown message again.
    Retry {
        row: i64,
    },
    /// The user has seen this chat: clear its unread count and tell WhatsApp.
    MarkRead {
        chat: String,
    },
    /// Ask for a code to link by entering it on the phone, instead of the QR.
    PairPhone {
        number: String,
    },
    /// Answer a business message with one of its buttons or list rows.
    Respond {
        row: i64,
        pick: crate::model::ReplyPick,
    },
}

/// Something to do to a whole chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChatAction {
    Pin(bool),
    /// Mute until this time (unix ms), -1 for always; 0 unmutes.
    Mute(i64),
    Archive(bool),
    MarkUnread,
    /// Add to or take out of Favourites.
    Favorite(bool),
    /// Delete every message but keep the chat.
    Clear,
    /// Delete every message and the chat.
    Delete,
}

/// Notifications for the UI.
/// What can be done to a group. Members are named by their JIDs.
#[derive(Clone, Debug)]
pub enum GroupAct {
    Rename(String),
    /// An empty description deletes it.
    Describe(String),
    Add(String),
    Remove(String),
    Promote(String),
    Demote(String),
    Leave,
    /// Get the invite link; `true` replaces the old one first.
    Invite(bool),
}

#[derive(Debug)]
pub enum Update {
    OnceAvailable(std::collections::HashSet<MediaKey>),
    /// The current call, or the one just over.
    Call(Option<crate::calls::Call>),
    /// Where the pictures of the call with this number are drawn.
    CallScreens(u64, Screens),
    /// Who is speaking in the call with this number changed.
    CallSpeaking(u64, crate::calls::Speaking),
    /// The link to a call was made.
    CallLink(String),
    /// A call rang and nobody here took it.
    MissedCall {
        chat: String,
        name: String,
        video: bool,
    },
    HistoryStored,
    Link(Link),
    /// Stored data changed: reload what's visible.
    DataChanged,
    /// Local data was wiped (after unlink).
    Wiped,
    /// The phone-linking code, or why there is none.
    PairCode(Result<String, String>),
    /// Something the user asked for went wrong; say so.
    Problem(String),
    /// New messages, reactions and Status posts from chats that aren't muted.
    Notify(Vec<Notice>),
    /// A message written here has gone out.
    Sent,
    /// A contact's security code changed: their number, and linked id.
    SecurityChanged(String, Option<String>),
    /// A group's invite link.
    Invite(String, String),
    /// A group we just made or joined: open it.
    Open(String),
    /// A plugin filled the message box.
    PluginDraft(String),
    /// The palette commands running plugins offer.
    /// The running plugins' palette commands, and the panels they offer.
    /// What running plugins add to the + menu.
    PluginCompose(Vec<crate::plugins::ComposeEntry>),
    PluginCommands(
        Vec<crate::plugins::PluginCommand>,
        Vec<crate::plugins::PanelEntry>,
    ),
    /// A plugin's panel to show; None closes it.
    PluginPanel {
        plugin: String,
        panel: Option<crate::plugins::Panel>,
    },
}

/// A message stored for the first time that arrived live: from someone
/// else, or from our phone.
struct Fresh {
    from_me: bool,
    once: Option<(MediaKey, Box<wa::Message>)>,
    chat: String,
    sender: String,
    id: String,
    ts: i64,
    kind: Kind,
    body: Option<String>,
    /// Not a message but someone's new reaction to the message `id`.
    reaction: Option<String>,
}

/// Start the WhatsApp thread. It runs until the command sender is dropped.
pub fn start(paths: Paths, ui: UiSender<Update>, cache_mib: u32) -> UnboundedSender<Command> {
    let (cmd_tx, cmd_rx) = unbounded_channel();
    std::thread::Builder::new()
        .name("wasabi-wa".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("wasabi-wa-rt")
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(supervise(
                paths,
                cmd_rx,
                ui,
                i64::from(cache_mib) * 1024 * 1024,
            ));
        })
        .expect("spawn WhatsApp thread");
    cmd_tx
}

enum End {
    /// The UI went away: stop for good.
    Quit,
    /// Unlinked: wipe local data and start pairing again.
    LoggedOut,
    /// The client stopped for another reason: start it again.
    Stopped,
}

async fn supervise(
    paths: Paths,
    mut commands: UnboundedReceiver<Command>,
    ui: UiSender<Update>,
    mut cache_cap: i64,
) {
    loop {
        let end = session(&paths, &mut commands, &ui, &mut cache_cap).await;
        match end {
            Ok(End::Quit) => return,
            Ok(End::LoggedOut) => {
                if let Err(e) = wipe(&paths) {
                    log::error!("could not delete local data after unlink: {e:#}");
                }
                let _ = ui.unbounded_send(Update::Wiped);
            }
            Ok(End::Stopped) => {
                let _ = ui.unbounded_send(Update::Link(Link::Offline));
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(e) => {
                log::error!("WhatsApp session failed: {e:#}");
                let _ = ui.unbounded_send(Update::Link(Link::Offline));
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

/// Forwards every event, in order, without ever dropping one.
struct Forward(UnboundedSender<Arc<Event>>);

impl EventHandler for Forward {
    fn handle_event(&self, event: Arc<Event>) {
        let _ = self.0.send(event);
    }
}

async fn session(
    paths: &Paths,
    commands: &mut UnboundedReceiver<Command>,
    ui: &UiSender<Update>,
    cap: &mut i64,
) -> Result<End> {
    // Changed from Settings while the session runs, and kept for the next.
    let mut cache_cap = *cap;
    paths.create_private()?;
    let mut store = Store::open(&paths.app_db)?;
    store.write(|w| w.trim_media(cache_cap))?;
    // Before the window shows anything.
    expiry::sweep(&mut store, ui);
    // The window reads nothing from a database still being brought up to date,
    // and may have looked before this one was.
    let _ = ui.unbounded_send(Update::DataChanged);
    let mut media = media::Loader::new(cache_cap);
    let portraits = portrait::Portraits::new(&paths.account);
    let mut files = files::Files::default();
    let mut available = files.available();
    let _ = ui.unbounded_send(Update::OnceAvailable(available.clone()));
    let wa_url = paths.wa_db.to_str().context("non-UTF-8 data path")?;
    let backend = SqliteStore::open(wa_url)
        .await
        .context("open WhatsApp store")?;

    let (event_tx, mut events) = unbounded_channel();
    let bot = Bot::builder()
        .with_backend(backend)
        .with_event_handler(Forward(event_tx))
        // Online only while the window is in use, as on WhatsApp Web: an
        // always-connected device that says it's available keeps the
        // phone from notifying.
        .with_presence_policy(whatsapp_rust::PresencePolicy::Manual)
        .build()
        .await
        .context("build WhatsApp client")?;
    let client = bot.client();
    let mut running = bot.spawn();
    let _ = ui.unbounded_send(Update::Link(Link::Starting));

    // Sends that were in flight when wasabi last stopped.
    store.write(|w| w.recover_outbox())?;
    // Polls stored before wasabi kept their options.
    store.write(|w| {
        for (chat, id, raw) in w.polls_without_options()? {
            let poll = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&raw)
                .ok()
                .and_then(|m| poll_def(&m));
            if let Some((options, selectable)) = poll {
                w.set_poll_options(&chat, &id, &options, selectable)?;
            }
        }
        Ok(())
    })?;
    let (steps, mut uploads) = unbounded_channel::<upload::Step>();
    let (sender, mut failures) = start_sender(client.clone(), steps);
    let mut online = false;
    // Whether the window is in use, so we may show as online.
    let mut looking = false;
    let (resynced_tx, mut resynced) = unbounded_channel::<bool>();
    // Changes to stored messages, once WhatsApp has its answer.
    let (done_tx, mut done) = unbounded_channel::<Done>();
    // Changes to chats and contacts are sent one after another, so two quick
    // clicks on a switch can't arrive the wrong way round.
    let (in_order, mut waiting) = unbounded_channel::<futures::future::BoxFuture<'static, ()>>();
    tokio::spawn(async move {
        while let Some(change) = waiting.recv().await {
            change.await;
        }
    });
    let mut resync_running = false;
    let (mut calls, mut call_notes) = call::Calls::new(client.clone(), ui.clone());
    let mut network = network::Watch::default();
    let mut looked = tokio::time::Instant::now();

    loop {
        let now_available = files.available();
        if now_available != available {
            available = now_available;
            let _ = ui.unbounded_send(Update::OnceAvailable(available.clone()));
        }
        let expiring = expiry::sweep(&mut store, ui);
        media.start(&mut store, &client, online);
        files.pump(&mut store, online.then(|| client.clone()), cache_cap);
        tokio::select! {
            // The next turn removes it.
            () = tokio::time::sleep(expiring.unwrap_or_default()), if expiring.is_some() => {}
            () = tokio::time::sleep_until(looked + network::every(calls.busy())), if online => {
                looked = tokio::time::Instant::now();
                if network.changed() {
                    log::info!("the network changed: connecting again");
                    online = false;
                    let _ = ui.unbounded_send(Update::Link(Link::Offline));
                    // The library doesn't tell of a drop that was asked for.
                    calls.lost(&mut store)?;
                    let client = client.clone();
                    tokio::spawn(async move { client.reconnect_immediately().await });
                }
            }
            Some(step) = uploads.recv() => step.run(&mut store,cache_cap),
            result = files.next() => {
                if let Some(completed) = result {files.finish(completed,&mut store, cache_cap);}
            }
            loaded = media.next() => {
                if let Some(loaded) = loaded {
                    media.finish(&mut store, loaded);
                }
            }
            event = events.recv() => {
                let Some(event) = event else { continue };
                match &*event {
                    Event::Connected(_) => {
                        online = true;
                        network.connected();
                        if looking {
                            tokio::spawn(send_presence(client.clone(), true));
                        }
                    }
                    Event::Disconnected(_) => online = false,
                    _ => {}
                }
                if let Err(e) = calls.event(&event, &mut store) {
                    log::error!("could not handle a call: {e:#}");
                }
                match on_event(&event, &mut store, ui, &mut files) {
                    Ok(Some(End::LoggedOut)) => {
                        calls.clear();
                        stop(running).await;
                        return Ok(End::LoggedOut);
                    }
                    Ok(_) => {}
                    Err(e) => log::error!("could not store a WhatsApp event: {e:#}"),
                }
                if matches!(&*event, Event::Messages(_) | Event::HistorySync(_) | Event::DeleteMessageForMeUpdate(_)) {
                    files.prune(&mut store);
                }
                if online
                    && matches!(&*event, Event::Messages(_) | Event::HistorySync(_) | Event::Connected(_))
                    && let Err(e) = open_votes(&mut store, &client, &done_tx)
                {
                    log::warn!("could not open poll votes: {e:#}");
                }
                if online && let Event::GroupUpdate(u) = &*event {
                    // Someone changed a group: read it again.
                    tokio::spawn(load_members(client.clone(), jid(&u.group_jid), done_tx.clone()));
                }
                if online && matches!(&*event, Event::Connected(_)) {
                    remember_own_ids(&client, &mut store)?;
                    // Our name and number show on the Profile page.
                    let _ = ui.unbounded_send(Update::DataChanged);
                    flush_outbox(&mut store, &sender)?;
                    tokio::spawn(contact::load_blocklist(client.clone(), done_tx.clone()));
                    if !resync_running && store.meta(CHAT_STATE_SNAPSHOT)?.is_none() {
                        resync_running = true;
                        tokio::spawn(resync_chat_state(client.clone(), resynced_tx.clone()));
                    }
                }
            }
            Some(note) = call_notes.recv() => calls.note(note, &mut store)?,
            done = resynced.recv() => {
                resync_running = false;
                // One attempt per account, whatever the result: repeated
                // snapshot requests are how a client gets refused.
                let result = if done == Some(true) { "done" } else { "failed" };
                store.write(|w| w.set_meta(CHAT_STATE_SNAPSHOT, result))?;
            }
            Some(d) = done.recv() => {
                store.write(|w| match &d {
                    Done::Unreacted(t) => w.restore_reaction(&t.chat_jid, &t.msg_id, t.mine.as_ref()),
                    Done::Edited(t, text) => w.edit(&t.chat_jid, ME, true, &t.msg_id, text),
                    Done::Revoked(t) => w.revoke(&t.chat_jid, &t.sender_jid, t.from_me, &t.msg_id),
                    Done::Starred(t, on) => w.set_starred(&t.chat_jid, &t.msg_id, *on),
                    Done::Pinned(t, ts_ms, until) => w.set_pin(&t.chat_jid, &t.msg_id, *ts_ms, *until),
                    Done::ChatRestored(chat, before) => restore_chat(w, chat, *before),
                    Done::Cleared(chat, upto, remove) => w.clear_chat(chat, *upto, *remove),
                    Done::Group(chat, facts) => w.set_group(chat, facts),
                    Done::Blocklist(ids) => w.set_blocklist(ids),
                    Done::Block(ids, blocked) => w.set_blocked(ids, *blocked),
                    Done::Timer(chat, secs) => w.set_timer(chat, *secs),
                    Done::Joined(chat) => w.joined(chat, chrono::Utc::now().timestamp()),
                    Done::Voted(v, choices) => w.poll_vote(&v.chat_jid, &v.poll_id, &v.voter, v.ts_ms, choices),
                    Done::PollSent(chat, message, id) => apply_content(
                        w,
                        chat,
                        ME,
                        true,
                        id,
                        chrono::Utc::now().timestamp(),
                        message,
                        Status::Sent,
                        false,
                    )
                    .map(|_| ()),
                    Done::Followed(list) => w.followed_channels(list),
                    Done::Posts(chat, posts) => posts.iter().try_for_each(|p| {
                        apply_content(
                            w,
                            chat,
                            if p.from_me { ME } else { chat },
                            p.from_me,
                            &p.id,
                            p.ts,
                            &p.message,
                            Status::Read,
                            false,
                        )
                        .map(|_| ())
                    }),
                    Done::Channel(chat, name) => w.upsert_chat(chat, Some(name), None, None, None),
                    Done::Unfollowed(chat) => w.forget_channel(chat),
                    Done::StatusDeleted(id) => w.revoke(crate::store::STATUS, ME, true, id),
                    Done::Posted(message, id) => apply_content(
                        w,
                        crate::store::STATUS,
                        ME,
                        true,
                        id,
                        chrono::Utc::now().timestamp(),
                        message,
                        Status::Sent,
                        false,
                    )
                    .map(|_| ()),
                    Done::Failed(_) => Ok(()),
                })?;
                if let Done::Failed(problem) = d {
                    let _ = ui.unbounded_send(Update::Problem(problem));
                }
                let _ = ui.unbounded_send(Update::DataChanged);
            }
            Some(id) = failures.recv() => {
                // The original row may have been deleted while uploading.
                // Handle a failure like a negative ACK for that message id.
                log::warn!("could not hand message to WhatsApp");
                store.write(|w| w.server_ack(&id, false))?;
                let _ = ui.unbounded_send(Update::DataChanged);
            }
            command = commands.recv() => match command {
                Some(Command::Call(command)) => calls.command(command, online, &mut store)?,
                Some(Command::SendFiles{chat,files,caption}) => {
                    if store.write(|w|upload::queue(w,&chat,files,caption)).is_err() {
                        let _ = ui.unbounded_send(Update::Problem("Could not queue the attachment.".into()));
                    } else {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {flush_outbox(&mut store,&sender)?;}
                    }
                }
                Some(Command::GetFile{key,kind,reply}) => files.request(&mut store,online.then(||client.clone()),key,kind,reply),
                Some(Command::Played(key)) => {
                    if online && key.sender != ME && let Ok(chat) = key.chat.parse::<Jid>() {
                        let client = client.clone();
                        tokio::spawn(async move {
                            let sender = if chat.server == Server::Group {key.sender.parse().ok()} else {None};
                            let _ = client.mark_as_played(&chat,sender.as_ref(),&[key.id.as_str()]).await;
                        });
                    }
                }
                Some(Command::Older { chat, id, from_me, ts, mut reply }) => {
                    if !online || reply.is_closed() {
                        continue;
                    }
                    let Ok(jid) = chat.parse() else {continue};
                    let client = client.clone();
                    tokio::spawn(async move {
                        tokio::select! {
                            _ = reply.closed() => {}
                            result = client.fetch_message_history(&jid, &id, from_me, ts.saturating_mul(1000), 60) => {
                                let _ = reply.send(result.is_ok());
                            }
                        }
                    });
                }
                Some(Command::Portrait { address, reply }) => {
                    if !reply.is_closed() {
                        portraits.request(&client, online, address, reply);
                    }
                }
                Some(Command::LoadMedia { key, fit, hd, fetch, reply }) => media.request(key, (fit, hd, fetch), reply),
                Some(Command::Prefetch { key, kind }) => files.want(key, kind),
                Some(Command::StopPrefetch(kind)) => files.unwant(kind),
                Some(Command::FullPhoto { address, reply }) => {
                    portraits.full(&client, online, address, reply);
                }
                Some(Command::ContactInfo { jid, reply }) => {
                    if online {
                        tokio::spawn(contact::about(client.clone(), jid, reply));
                        tokio::spawn(contact::load_blocklist(client.clone(), done_tx.clone()));
                    }
                }
                Some(Command::Block { jid, blocked }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    // Shown at once; set back if WhatsApp doesn't take it.
                    store.write(|w| w.set_blocked(std::slice::from_ref(&jid), blocked))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    let _ = in_order.send(Box::pin(contact::set_blocked(client.clone(), jid, blocked, done_tx.clone())));
                }
                Some(Command::SetTimer { chat, secs }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    let before = store.timer(&chat)?;
                    if before.is_some() {
                        store.write(|w| w.set_timer(&chat, secs))?;
                        let _ = ui.unbounded_send(Update::DataChanged);
                    }
                    let _ = in_order.send(Box::pin(contact::set_timer(client.clone(), chat, secs, before, done_tx.clone())));
                }
                Some(Command::Presence(now)) => {
                    if now != looking {
                        looking = now;
                        if online {
                            tokio::spawn(send_presence(client.clone(), now));
                        }
                    }
                }
                Some(Command::Typing { chat, on }) => {
                    if online && looking {
                        tokio::spawn(send_typing(client.clone(), chat, on));
                    }
                }
                Some(Command::Account(request)) => {
                    account::handle(request, account::Session {
                        store: &mut store,
                        media: &mut media,
                        cache_cap: &mut cache_cap,
                        client: &client,
                        online,
                        ui,
                        paths,
                        done: &done_tx,
                    })?;
                    *cap = cache_cap;
                }
                Some(Command::Logout) => {
                    calls.lost(&mut store)?;
                    calls.clear();
                    let report = client.logout().await;
                    log::info!("logout: {report:?}");
                    stop(running).await;
                    return Ok(End::LoggedOut);
                }
                Some(Command::SendText { chat, text, reply_to }) => {
                    let id = new_message_id();
                    let now = chrono::Utc::now().timestamp();
                    store.write(|w| w.queue_text(&chat, &id, &text, now, reply_to))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    if online {
                        flush_outbox(&mut store, &sender)?;
                    }
                }
                Some(Command::SendComposed { chat, draft, reply }) => {
                    let now = chrono::Utc::now().timestamp();
                    let queued = compose::queue(&mut store, &chat, &draft, &new_message_id(), now);
                    let saved = queued.is_ok();
                    let _ = reply.send(queued);
                    if saved {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {
                            flush_outbox(&mut store, &sender)?;
                        }
                    }
                }
                Some(Command::SendContacts { chat, people }) => {
                    let now = chrono::Utc::now().timestamp();
                    match vcard::queue(&mut store, &chat, &people, &new_message_id(), now) {
                        Ok(()) => {
                            let _ = ui.unbounded_send(Update::DataChanged);
                            if online {
                                flush_outbox(&mut store, &sender)?;
                            }
                        }
                        Err(problem) => {
                            let _ = ui.unbounded_send(Update::Problem(problem));
                        }
                    }
                }
                Some(Command::Respond { row, pick }) => {
                    let now = chrono::Utc::now().timestamp();
                    if queue_response(&mut store, row, pick, &new_message_id(), now)? {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {
                            flush_outbox(&mut store, &sender)?;
                        }
                    } else {
                        let _ = ui.unbounded_send(Update::Problem(
                            "This button can't be answered from wasabi.".into(),
                        ));
                    }
                }
                Some(Command::MarkRead { chat }) => {
                    let unread = store.write(|w| w.take_unread(&chat))?;
                    if !unread.is_empty() {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        // Channels are read without telling anyone.
                        if online && !crate::store::is_update(&chat) {
                            tokio::spawn(send_read(client.clone(), chat, unread));
                        }
                    }
                }
                Some(Command::PairPhone { number }) => {
                    let client = client.clone();
                    let ui = ui.clone();
                    tokio::spawn(async move {
                        let options = whatsapp_rust::pair_code::PairCodeOptions {
                            phone_number: number,
                            show_push_notification: true,
                            ..Default::default()
                        };
                        let result = client.pair_with_code(options).await.map_err(|e| {
                            log::warn!("phone linking failed: {e}");
                            let e = e.to_string();
                            if e.contains("bad-request") || e.contains("rate") {
                                "WhatsApp turned the request down. This often means too many \
                                 tries: wait a few minutes, check the number and try again."
                                    .to_owned()
                            } else {
                                format!("Couldn't get a code: {e}")
                            }
                        });
                        let _ = ui.unbounded_send(Update::PairCode(result));
                    });
                }
                Some(Command::React { row, emoji }) => {
                    if !online {
                        log::info!("not reacting while offline");
                        continue;
                    }
                    let Some(target) = store.write(|w| w.message_target(row))? else {
                        continue;
                    };
                    let now = chrono::Utc::now().timestamp_millis();
                    store.write(|w| w.react(&target.chat_jid, &target.msg_id, ME, true, &emoji, now))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    tokio::spawn(send_reaction(client.clone(), target, emoji, done_tx.clone()));
                }
                Some(Command::Edit { row, text }) => {
                    let target = store.write(|w| w.message_target(row))?;
                    match target {
                        Some(t) if t.from_me && online => {
                            tokio::spawn(send_edit(client.clone(), t, text, done_tx.clone()));
                        }
                        Some(_) if !online => {
                            let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        }
                        _ => {}
                    }
                }
                Some(Command::Delete { row, for_everyone }) => {
                    let Some(t) = store.write(|w| w.message_target(row))? else {
                        continue;
                    };
                    if for_everyone {
                        // Others' messages only in groups, as an admin; the
                        // server checks that we are one.
                        if !t.from_me && !t.chat_jid.ends_with("@g.us") {
                            continue;
                        }
                        if !online {
                            let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                            continue;
                        }
                        tokio::spawn(send_revoke(client.clone(), t, done_tx.clone()));
                    } else {
                        store.write(|w| w.hide(&t.chat_jid, &t.sender_jid, t.from_me, &t.msg_id))?;
                        let _ = ui.unbounded_send(Update::DataChanged);
                        files.forget(&t.chat_jid,&t.msg_id);
                        // Tell our other devices; if this fails they keep it.
                        if online && !t.msg_id.starts_with(crate::calls::RECORD_ID) {
                            tokio::spawn(sync_delete_for_me(client.clone(), t));
                        }
                    }
                }
                Some(Command::Star { row, starred }) => {
                    let Some(t) = store.write(|w| w.message_target(row))? else {
                        continue;
                    };
                    // Shown at once; set back if WhatsApp doesn't take it.
                    store.write(|w| w.set_starred(&t.chat_jid, &t.msg_id, starred))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    if online {
                        tokio::spawn(sync_star(client.clone(), t, starred, done_tx.clone()));
                    } else {
                        let _ = done_tx.send(Done::Starred(t, !starred));
                        let _ = done_tx.send(Done::Failed(OFFLINE.into()));
                    }
                }
                Some(Command::Pin { row, secs }) => {
                    let Some(t) = store.write(|w| w.message_target(row))? else {
                        continue;
                    };
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(send_pin(client.clone(), t, secs, done_tx.clone()));
                }
                Some(Command::ChatAction { chat, action }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    let last = store.write(|w| w.last_message_target(&chat))?;
                    let favorites = match action {
                        ChatAction::Favorite(on) => store.write(|w| w.favorites_with(&chat, on))?,
                        _ => Vec::new(),
                    };
                    let before = store.write(|w| change_chat(w, &chat, action))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    let _ = in_order.send(Box::pin(chat_action(
                        client.clone(), chat, action, last, favorites, before, done_tx.clone(),
                    )));
                }
                Some(Command::CreatePoll { chat, question, options, multiple }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(create_poll(client.clone(), chat, question, options, multiple, done_tx.clone()));
                }
                Some(Command::Vote { row, choices }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    if let Some((target, poll)) = store.write(|w| w.poll_source(row))? {
                        tokio::spawn(send_vote(client.clone(), target, poll, choices, done_tx.clone()));
                    }
                }
                Some(Command::Group { chat, act }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(group_act(client.clone(), chat, act, ui.clone(), done_tx.clone()));
                }
                Some(Command::CreateGroup { name }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(create_group(client.clone(), name, ui.clone(), done_tx.clone()));
                }
                Some(Command::JoinGroup { link }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(join_group(client.clone(), link, ui.clone(), done_tx.clone()));
                }
                Some(Command::PluginShown { chat, sender, msg_id, plugin, shown, deleted }) => {
                    store.write(|w| {
                        // An answer about what the message used to say can
                        // arrive after it's gone: it no longer applies.
                        if !deleted && w.is_deleted(&chat, &sender, &msg_id)? {
                            return Ok(());
                        }
                        w.plugin_shown(&chat, &sender, &msg_id, &plugin, &shown)
                    })?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                }
                Some(Command::Channels) => {
                    if online {
                        tokio::spawn(channels::refresh(client.clone(), done_tx.clone()));
                    }
                }
                Some(Command::OpenChannel { chat }) => {
                    if online {
                        tokio::spawn(channels::open(client.clone(), chat, done_tx.clone()));
                    }
                }
                Some(Command::StatusAudience { reply }) => {
                    let audience = status_audience(&store, &client).map(|a| a.describe());
                    let _ = reply.send(audience);
                }
                Some(Command::PostStatus { text, file }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    // Worked out again at send time, never taken from the form.
                    match status_audience(&store, &client) {
                        Ok(audience) => {
                            tokio::spawn(post_status(client.clone(), text, file, audience, done_tx.clone()));
                        }
                        Err(problem) => {
                            let _ = ui.unbounded_send(Update::Problem(problem));
                        }
                    }
                }
                Some(Command::FollowChannel { link }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(channels::follow(client.clone(), link, done_tx.clone()));
                }
                Some(Command::UnfollowChannel { chat }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    tokio::spawn(channels::unfollow(client.clone(), chat, done_tx.clone()));
                }
                Some(Command::DeleteStatus { id }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        continue;
                    }
                    match status_audience(&store, &client) {
                        Ok(audience) => {
                            tokio::spawn(delete_status(client.clone(), id, audience, done_tx.clone()));
                        }
                        Err(problem) => {
                            let _ = ui.unbounded_send(Update::Problem(problem));
                        }
                    }
                }
                Some(Command::StatusSeen { sender, ts }) => {
                    let ids = store.write(|w| w.status_seen(&sender, ts))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    // Tell the poster, as the phone does when read receipts are on.
                    if online && !ids.is_empty() {
                        let seen = ids.into_iter().map(|id| (sender.clone(), id)).collect();
                        tokio::spawn(send_read(client.clone(), crate::store::STATUS.into(), seen));
                    }
                }
                Some(Command::LoadMembers { chat }) => {
                    if online {
                        tokio::spawn(load_members(client.clone(), chat, done_tx.clone()));
                    }
                }
                Some(Command::SendSticker { row, chat }) => {
                    let id = new_message_id();
                    let now = chrono::Utc::now().timestamp();
                    if store.write(|w| w.queue_sticker(&chat, &id, row, now))? {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {
                            flush_outbox(&mut store, &sender)?;
                        }
                    } else {
                        let _ = ui.unbounded_send(Update::Problem(
                            "This sticker can't be sent from wasabi.".into(),
                        ));
                    }
                }
                Some(Command::Forward { row, chat }) => {
                    let id = new_message_id();
                    let now = chrono::Utc::now().timestamp();
                    if store.write(|w| w.queue_forward(&chat, &id, row, now))? {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {
                            flush_outbox(&mut store, &sender)?;
                        }
                    } else {
                        let _ = ui.unbounded_send(Update::Problem(
                            "This message can't be forwarded from wasabi.".into(),
                        ));
                    }
                }
                Some(Command::SaveDraft { chat, text }) => {
                    store.write(|w| w.set_draft(&chat, &text))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                }
                Some(Command::SetBackground { chat, colour }) => {
                    store.write(|w| w.set_background(&chat, colour))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                }
                Some(Command::Retry { row }) => {
                    if store.write(|w| w.requeue(row))? {
                        let _ = ui.unbounded_send(Update::DataChanged);
                        if online {
                            flush_outbox(&mut store, &sender)?;
                        }
                    }
                }
                None => {
                    stop(running).await;
                    return Ok(End::Quit);
                }
            },
            outcome = &mut running => {
                log::warn!("WhatsApp client stopped: {outcome:?}");
                calls.lost(&mut store)?;
                return Ok(End::Stopped);
            }
        }
    }
}

/// A task that sends outbox messages one at a time, in order, so a slow send
/// never holds up incoming events.
fn start_sender(
    client: Arc<Client>,
    steps: UnboundedSender<upload::Step>,
) -> (UnboundedSender<Outgoing>, UnboundedReceiver<String>) {
    let (queue_tx, mut queue) = unbounded_channel::<Outgoing>();
    let (failed, failures) = unbounded_channel();
    tokio::spawn(async move {
        // End the current upload and discard queued work on logout.
        tokio::select! {
            biased;
            _ = failed.closed() => {}
            _ = async {
                while let Some(m) = queue.recv().await {
                    if send_one(&client, &m, &steps).await.is_err()
                        && failed.send(m.msg_id).is_err()
                    {
                        break;
                    }
                }
            } => {}
        }
    });
    (queue_tx, failures)
}

async fn send_one(
    client: &Client,
    m: &Outgoing,
    steps: &UnboundedSender<upload::Step>,
) -> Result<()> {
    let to: Jid = m.chat_jid.parse().context("bad chat address")?;
    let id = MessageId::try_from(m.msg_id.clone()).context("bad message id")?;
    let message = if let Some(raw) = &m.media {
        upload::prepare(client, m, raw, steps).await?
    } else if let Some(stored) = m.response.as_deref().and_then(stored_ready) {
        if interactive::is_response(&stored) {
            answer(client, &to, m, stored)?
        } else {
            stored
        }
    } else {
        match (&m.forward, &m.quote) {
            (Some(ForwardBody::Raw(raw)), _) => {
                use whatsapp_rust::wacore::proto_helpers::MessageExt;
                let original = <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw)
                    .context("stored message is unreadable")?;
                anyhow::ensure!(!contains_once(&original), "cannot forward view-once media");
                // An answer means nothing elsewhere: forward its text.
                if interactive::is_response(original.get_base_message()) {
                    forwarded_text(&m.body)
                } else {
                    original.prepare_for_forward()
                }
            }
            (Some(ForwardBody::Text), _) => forwarded_text(&m.body),
            (None, None) if m.mentions.is_empty() => {
                let mut message = wa::Message::default();
                message.conversation = Some(m.body.clone());
                message
            }
            (None, None) => {
                use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
                let mut context = wa::ContextInfo::default();
                context.mentioned_jid = m.mentions.clone();
                wa::Message::text_with_context(m.body.clone(), context)
            }
            (None, Some(q)) => {
                use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
                let context = quoting(client, &to, q, &m.mentions)?;
                wa::Message::text_with_context(m.body.clone(), context)
            }
        }
    };
    let message = contact::with_timer(message, m.expiration);
    let mut options = SendOptions::default().with_message_id(id);
    if m.expiration > 0 {
        options = options.with_ephemeral_expiration(m.expiration);
    }
    client
        .send(SendRequest::new(&to, message).with_options(options))
        .await?;
    Ok(())
}

fn forwarded_text(body: &str) -> wa::Message {
    use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
    let mut context = wa::ContextInfo::default();
    context.is_forwarded = Some(true);
    context.forwarding_score = Some(1);
    wa::Message::text_with_context(body.to_owned(), context)
}

/// The context of a reply in `to` that quotes `q`.
fn quoting(
    client: &Client,
    to: &Jid,
    q: &OutQuote,
    mentions: &[String],
) -> Result<wa::ContextInfo> {
    use whatsapp_rust::wacore::proto_helpers::{MessageBuilderExt, MessageExt};
    let mut context = wa::ContextInfo::default();
    context.mentioned_jid = mentions.to_vec();
    context.stanza_id = Some(q.msg_id.clone());
    context.participant = Some(if q.sender == ME {
        // Our own message: name us as its author, by the same kind of id the
        // chat uses.
        let own = if to.server == Server::Group {
            client.lid().or_else(|| client.pn())
        } else {
            client.pn()
        };
        own.map(|j| jid(&j)).context("own id unknown")?
    } else {
        q.sender.clone()
    });
    // A private reply says which group the message was in.
    context.remote_jid = q.chat.clone();
    // Quote the original as it was sent, or failing that its text.
    let original = q
        .raw
        .as_deref()
        .and_then(|raw| waproto::protobuf::Message::decode_from_slice(raw).ok())
        .filter(|m| !contains_once(m))
        .unwrap_or_else(|| wa::Message::text(q.preview.clone()));
    context.quoted_message =
        waproto::protobuf::MessageField::from_box(original.prepare_for_quote());
    Ok(context)
}

/// A message saved ready to send, if that's what these bytes are: our answer
/// to a business message, or one written in wasabi.
fn stored_ready(raw: &[u8]) -> Option<wa::Message> {
    <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw)
        .ok()
        .filter(|m| {
            interactive::is_response(m)
                || m.interactive_message.is_set()
                || m.contact_message.is_set()
                || m.contacts_array_message.is_set()
        })
}

/// A response with the message it answers quoted.
fn answer(
    client: &Client,
    to: &Jid,
    m: &Outgoing,
    mut response: wa::Message,
) -> Result<wa::Message> {
    use whatsapp_rust::wacore::proto_helpers::MessageExt;
    let q = m.quote.as_ref().context("answer without its question")?;
    let context = quoting(client, to, q, &[])?;
    anyhow::ensure!(response.set_context_info(context), "answer can't quote");
    Ok(response)
}

/// Save the answer to a business message with its outbox entry. False if the
/// message offers no such choice, or can't be answered.
fn queue_response(
    store: &mut Store,
    row: i64,
    pick: crate::model::ReplyPick,
    id: &str,
    now: i64,
) -> Result<bool> {
    let Some((chat, raw)) = store.raw_message(row)? else {
        return Ok(false);
    };
    // Channels and Status take no answers.
    if chat.ends_with("@newsletter") || chat == "status@broadcast" {
        return Ok(false);
    }
    let response = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&raw)
        .ok()
        .and_then(|original| interactive::response(&original, pick));
    let Some((label, response)) = response else {
        return Ok(false);
    };
    let bytes = waproto::protobuf::Message::encode_to_vec(&response);
    store.write(|w| w.queue_response(&chat, id, &label, now, row, &bytes))?;
    Ok(true)
}

/// Save this account's own ids, so the store can tell when a reply quotes
/// one of our messages.
fn remember_own_ids(client: &Client, store: &mut Store) -> Result<()> {
    let pn = client.pn().map(|j| jid(&j));
    let lid = client.lid().map(|j| jid(&j));
    let name = client.push_name();
    store.write(|w| {
        if let Some(pn) = &pn {
            w.set_meta("own_pn", pn)?;
        }
        // The name others see, shown on the Profile page.
        if !name.trim().is_empty() {
            w.set_meta("own_name", name.trim())?;
        }
        if let Some(lid) = &lid {
            w.set_meta("own_lid", lid)?;
        }
        Ok(())
    })
}

/// Set once wasabi holds a full copy of the chat settings (mute, pin,
/// archive, read). Versions before mute support never stored mutes.
const CHAT_STATE_SNAPSHOT: &str = "chat_state_snapshot_v1";

/// Rebuild the chat settings from the server's snapshot. Its events arrive
/// through the normal handlers, even when the final integrity check fails.
/// Runs once per account: asking often gets a client refused.
async fn resync_chat_state(client: Arc<Client>, done: UnboundedSender<bool>) {
    use whatsapp_rust::{AppStateResyncMode, WAPatchName};
    let collections = [
        WAPatchName::Regular,
        WAPatchName::RegularHigh,
        WAPatchName::RegularLow,
    ];
    let ok = match client
        .resync_app_state(collections, AppStateResyncMode::Snapshot)
        .await
    {
        Ok(report) if report.all_synced() => {
            log::info!("chat settings resynced");
            true
        }
        Ok(report) => {
            log::warn!("chat settings partly resynced: {report:?}");
            false
        }
        Err(e) => {
            log::warn!("could not resync chat settings: {e}");
            false
        }
    };
    let _ = done.send(ok);
}

/// Send read receipts (grouped by sender in groups) and sync the chat's read
/// state to the other devices. Respects the account's read-receipt setting.
/// Show as online or not.
async fn send_presence(client: Arc<Client>, available: bool) {
    if available && !crate::plugins::allows(crate::plugins::Signal::Online).await {
        return;
    }
    let presence = client.presence();
    let result = if available {
        presence.set_available().await
    } else {
        presence.set_unavailable().await
    };
    match result {
        Ok(()) => log::debug!("shown as {}", if available { "online" } else { "away" }),
        Err(e) => log::debug!("presence not sent: {e}"),
    }
}

/// Show "typing…" in a chat, or stop.
async fn send_typing(client: Arc<Client>, chat: String, on: bool) {
    let Ok(jid) = chat.parse::<Jid>() else {
        return;
    };
    if on && !crate::plugins::allows(crate::plugins::Signal::Typing(chat)).await {
        return;
    }
    let state = client.chatstate();
    let result = if on {
        state.send_composing(&jid).await
    } else {
        state.send_paused(&jid).await
    };
    match result {
        Ok(()) => log::debug!("typing {}", if on { "on" } else { "off" }),
        Err(e) => log::debug!("typing not sent: {e}"),
    }
}

async fn send_read(client: Arc<Client>, chat: String, unread: Vec<(String, String)>) {
    let Ok(chat_jid) = chat.parse::<Jid>() else {
        return;
    };
    // Receipts in groups and Status name whose message was read.
    let is_group = chat_jid.server == Server::Group || chat == crate::store::STATUS;
    // Only the receipts others see can be held back; our own devices still
    // learn the chat was read.
    let receipts = crate::plugins::allows(crate::plugins::Signal::Read(chat.clone())).await;
    let unread = if receipts { unread } else { Vec::new() };
    let mut by_sender: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (sender, id) in unread {
        by_sender.entry(sender).or_default().push(id);
    }
    for (sender, ids) in by_sender {
        let sender_jid = if is_group {
            match sender.parse::<Jid>() {
                Ok(j) => Some(j),
                Err(_) => continue,
            }
        } else {
            None
        };
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        if let Err(e) = client
            .mark_as_read(&chat_jid, sender_jid.as_ref(), &ids)
            .await
        {
            log::warn!("could not send read receipts: {e}");
        }
    }
    if let Err(e) = client
        .chat_actions()
        .mark_chat_as_read(&chat_jid, true, None)
        .await
    {
        log::warn!("could not sync read state: {e}");
    }
}

const OFFLINE: &str = "Not connected to WhatsApp. Try again once wasabi is online.";

/// How a change to a stored message turned out.
enum Done {
    /// Our reaction wasn't taken: put the old one back.
    Unreacted(MessageTarget),
    Edited(MessageTarget, String),
    Revoked(MessageTarget),
    /// A star that should be as given: set back when syncing it failed.
    Starred(MessageTarget, bool),
    /// We pinned this message until then (Unix seconds), or unpinned it.
    Pinned(MessageTarget, i64, Option<i64>),
    /// A chat as it was before a change WhatsApp didn't take.
    ChatRestored(String, ChatState),
    /// A chat's messages up to this time (unix seconds) went; with true,
    /// the chat too.
    Cleared(String, i64, bool),
    Group(String, crate::store::GroupFacts),
    /// Everyone blocked now.
    Blocklist(Vec<String>),
    /// We blocked or unblocked this contact.
    Block(Vec<String>, bool),
    /// We set this chat's disappearing-message timer.
    Timer(String, u32),
    /// We made or joined this group.
    Joined(String),
    /// A vote opened: the options chosen, by number.
    Voted(PendingVote, Vec<usize>),
    /// Our poll went out: its chat and the message as sent.
    PollSent(String, Arc<wa::Message>, String),
    /// The Channels followed now, with their names.
    Followed(Vec<(String, String)>),
    /// A channel's latest posts.
    Posts(String, Vec<channels::Post>),
    /// We followed this channel, by name.
    Channel(String, String),
    Unfollowed(String),
    /// Our Status post was deleted, by id.
    StatusDeleted(String),
    /// Our Status post went out: the message as sent, and its id.
    Posted(Arc<wa::Message>, String),
    /// Something to tell the user.
    Failed(String),
}

fn status_audience(store: &Store, client: &Client) -> Result<status::Audience, String> {
    let book = store.address_book().map_err(|e| e.to_string())?;
    let privacy = client.status().audience();
    status::audience(privacy.as_deref(), &book, |j| {
        store.canonical(&norm(j)).unwrap_or_else(|_| norm(j))
    })
}

/// The deletion goes to the same audience the post did, as worked out now.
async fn delete_status(
    client: Arc<Client>,
    id: String,
    audience: status::Audience,
    done: UnboundedSender<Done>,
) {
    let recipients: Vec<Jid> = audience
        .recipients
        .iter()
        .filter_map(|j| j.parse().ok())
        .collect();
    let result = match MessageId::try_from(id.clone()) {
        Ok(target) => {
            let options =
                whatsapp_rust::StatusSendOptions::default().with_privacy(audience.privacy());
            client
                .status()
                .revoke(target, &recipients, options)
                .await
                .map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    let _ = done.send(match result {
        Ok(_) => Done::StatusDeleted(id),
        Err(e) => {
            log::warn!("could not delete a Status post: {e}");
            Done::Failed("Couldn't delete your Status post. Try again.".into())
        }
    });
}

async fn post_status(
    client: Arc<Client>,
    text: String,
    file: Option<Box<crate::media::StatusFile>>,
    audience: status::Audience,
    done: UnboundedSender<Done>,
) {
    let recipients: Vec<Jid> = audience
        .recipients
        .iter()
        .filter_map(|j| j.parse().ok())
        .collect();
    let message = match file {
        None => status::text_post(&text),
        Some(file) => {
            let caption = (!text.is_empty()).then_some(text);
            match status::upload(&client, *file, caption).await {
                Ok(message) => message,
                Err(e) => {
                    log::warn!("could not upload a Status post: {e:#}");
                    let _ = done.send(Done::Failed(
                        "Couldn't upload your Status. Try again.".into(),
                    ));
                    return;
                }
            }
        }
    };
    // Looking up a large audience's devices can fail once and then work;
    // nothing is sent when it fails.
    let mut retried = false;
    let result = loop {
        let options = whatsapp_rust::StatusSendOptions::default().with_privacy(audience.privacy());
        match client
            .status()
            .send_raw(message.clone(), &recipients, options)
            .await
        {
            Err(e) if !retried && e.to_string().contains("bad-request") => {
                log::warn!("Status post refused, trying once more: {e}");
                retried = true;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            result => break result,
        }
    };
    let _ = done.send(match result {
        Ok(sent) => Done::Posted(Arc::new(message), sent.message_id.to_string()),
        Err(e) => {
            log::warn!("could not post to Status: {e}");
            Done::Failed("Couldn't post your Status. Try again.".into())
        }
    });
}

/// Fetch a group's members. Failures only mean mentions offer fewer names.
async fn load_members(client: Arc<Client>, chat: String, done: UnboundedSender<Done>) {
    let result = async {
        let jid: Jid = chat.parse()?;
        let meta = client.groups().fetch_metadata(&jid).await?;
        anyhow::Ok(crate::store::GroupFacts {
            subject: meta.subject.clone().filter(|s| !s.trim().is_empty()),
            members: meta
                .participants
                .iter()
                .map(|p| (self::jid(&p.jid), p.participant_type.is_admin()))
                .collect(),
            description: meta.description.clone().filter(|d| !d.trim().is_empty()),
            created: meta.creation_time.and_then(|t| i64::try_from(t).ok()),
            creator: meta.creator.as_ref().map(self::jid),
            settings: Some((
                meta.ephemeral
                    .as_ref()
                    .and_then(|e| e.expiration)
                    .unwrap_or(0),
                meta.is_locked,
            )),
        })
    }
    .await;
    match result {
        Ok(facts) => {
            let _ = done.send(Done::Group(chat, facts));
        }
        Err(e) => log::warn!("could not load group members: {e:#}"),
    }
}

/// Do something to a group, then read it again so what's shown is current.
async fn group_act(
    client: Arc<Client>,
    chat: String,
    act: GroupAct,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    use whatsapp_rust::{GroupDescription, GroupSubject};
    let result = async {
        let jid: Jid = chat.parse()?;
        let member = |m: &str| m.parse::<Jid>().map(|j| vec![j]);
        let groups = client.groups();
        let refused = |changes: Vec<whatsapp_rust::ParticipantChangeResponse>| match changes
            .iter()
            .find(|c| !c.is_ok())
        {
            Some(c) => Err(anyhow::anyhow!(
                "WhatsApp refused ({})",
                c.error
                    .as_deref()
                    .or(c.status.as_deref())
                    .unwrap_or("no reason")
            )),
            None => Ok(()),
        };
        match &act {
            GroupAct::Rename(name) => {
                groups
                    .set_subject(jid, GroupSubject::new(name.trim())?)
                    .await?
            }
            GroupAct::Describe(text) => {
                let text = text.trim();
                let description = (!text.is_empty())
                    .then(|| GroupDescription::new(text))
                    .transpose()?;
                groups
                    .set_description(
                        jid,
                        description,
                        whatsapp_rust::PreviousDescription::Resolve,
                    )
                    .await?
            }
            GroupAct::Add(m) => refused(groups.add_participants(jid, &member(m)?).await?)?,
            GroupAct::Remove(m) => refused(groups.remove_participants(jid, &member(m)?).await?)?,
            GroupAct::Promote(m) => refused(groups.promote_participants(jid, &member(m)?).await?)?,
            GroupAct::Demote(m) => refused(groups.demote_participants(jid, &member(m)?).await?)?,
            GroupAct::Leave => groups.leave(jid).await?,
            GroupAct::Invite(reset) => {
                let link = groups.get_invite_link(jid, *reset).await?;
                let link = if link.starts_with("https://") {
                    link
                } else {
                    format!("https://chat.whatsapp.com/{link}")
                };
                let _ = ui.unbounded_send(Update::Invite(chat.clone(), link));
            }
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) if matches!(act, GroupAct::Leave) => {
            let _ = done.send(Done::Group(chat, Default::default()));
        }
        Ok(()) if matches!(act, GroupAct::Invite(_)) => {}
        Ok(()) => load_members(client, chat, done).await,
        Err(e) => {
            log::warn!("group change failed: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't change the group: {e}")));
        }
    }
}

async fn create_group(
    client: Arc<Client>,
    name: String,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let options = whatsapp_rust::GroupCreateOptions::builder()
            .subject(name.trim())
            .build();
        let created = client.groups().create_group(options).await?;
        anyhow::Ok(self::jid(&created.metadata.id))
    }
    .await;
    match result {
        Ok(chat) => {
            let _ = done.send(Done::Joined(chat.clone()));
            load_members(client, chat.clone(), done).await;
            let _ = ui.unbounded_send(Update::Open(chat));
        }
        Err(e) => {
            log::warn!("could not create a group: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't create the group: {e}")));
        }
    }
}

/// The code in an invite link, or the code itself.
fn invite_code(link: &str) -> Option<&str> {
    let code = link.trim().trim_end_matches('/');
    let code = code.rsplit('/').next()?;
    let code = code.split(['?', '#']).next()?;
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric())).then_some(code)
}

async fn join_group(
    client: Arc<Client>,
    link: String,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let code = invite_code(&link).context("that isn't an invite link")?;
        anyhow::Ok(client.groups().join_with_invite_code(code).await?)
    }
    .await;
    match result {
        Ok(whatsapp_rust::JoinGroupResult::Joined(jid)) => {
            let chat = self::jid(&jid);
            let _ = done.send(Done::Joined(chat.clone()));
            load_members(client, chat.clone(), done).await;
            let _ = ui.unbounded_send(Update::Open(chat));
        }
        Ok(_) => {
            let _ = ui.unbounded_send(Update::Problem(
                "Asked to join: an admin has to approve it.".into(),
            ));
        }
        Err(e) => {
            log::warn!("could not join a group: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't join the group: {e}")));
        }
    }
}

/// The chat and sender of a stored message, as WhatsApp addresses them.
fn addressing(t: &MessageTarget) -> Result<(Jid, Option<Jid>, MessageId)> {
    let chat: Jid = t.chat_jid.parse()?;
    let sender = if chat.server == Server::Group && !t.from_me {
        Some(t.sender_jid.parse()?)
    } else {
        None
    };
    Ok((chat, sender, MessageId::try_from(t.msg_id.clone())?))
}

/// Send our reaction; if WhatsApp doesn't take it, ask for it to be undone.
async fn send_reaction(
    client: Arc<Client>,
    target: MessageTarget,
    emoji: String,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client.send_reaction(&message, &emoji).await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not send a reaction: {e:#}");
        let _ = done.send(Done::Unreacted(target));
    }
}

async fn send_edit(
    client: Arc<Client>,
    target: MessageTarget,
    text: String,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, _, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, None, true)?;
        let mut content = wa::Message::default();
        content.conversation = Some(text.clone());
        client
            .edit_message(whatsapp_rust::EditRequest::new(message, content))
            .await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Edited(target, text),
        Err(e) => {
            log::warn!("could not edit a message: {e:#}");
            Done::Failed(format!("Couldn't edit the message: {e}"))
        }
    });
}

async fn send_revoke(client: Arc<Client>, target: MessageTarget, done: UnboundedSender<Done>) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client.revoke_message(&message).await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Revoked(target),
        Err(e) => {
            log::warn!("could not delete a message for everyone: {e:#}");
            Done::Failed(format!("Couldn't delete the message for everyone: {e}"))
        }
    });
}

/// Star or unstar on our other devices, through app state like the phone.
async fn sync_star(
    client: Arc<Client>,
    target: MessageTarget,
    starred: bool,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        let actions = client.chat_actions();
        if starred {
            actions.star_message(&message).await?;
        } else {
            actions.unstar_message(&message).await?;
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not sync a star: {e:#}");
        let _ = done.send(Done::Starred(target, !starred));
        let _ = done.send(Done::Failed(format!("Couldn't star the message: {e}")));
    }
}

/// How long a pin lasts, as WhatsApp offers it: 24 hours, 7 days or 30 days.
fn pin_duration(secs: u32) -> whatsapp_rust::PinDuration {
    use whatsapp_rust::PinDuration;
    match secs {
        ..=86_400 => PinDuration::Hours24,
        2_592_000.. => PinDuration::Days30,
        _ => PinDuration::Days7,
    }
}

/// Pin or unpin a message for everyone in the chat.
async fn send_pin(
    client: Arc<Client>,
    target: MessageTarget,
    secs: Option<u32>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        match secs {
            Some(secs) => client.pin_message(&message, pin_duration(secs)).await?,
            None => client.unpin_message(&message).await?,
        };
        anyhow::Ok(())
    }
    .await;
    let now = chrono::Utc::now();
    let _ = done.send(match result {
        Ok(()) => Done::Pinned(
            target,
            now.timestamp_millis(),
            secs.map(|s| now.timestamp() + i64::from(s)),
        ),
        Err(e) => {
            log::warn!("could not pin a message: {e:#}");
            Done::Failed(format!("Couldn't pin the message: {e}"))
        }
    });
}

/// What a change to a chat may have to put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChatState {
    Pinned(bool),
    Archived(bool),
    Muted(i64),
    Read,
    Favorite(bool),
}

/// Store a change to a chat before WhatsApp has taken it, so it shows at
/// once. Returns what to put back if it isn't taken. Clearing and deleting
/// can't be put back, so they wait.
fn change_chat(w: &Writer<'_>, chat: &str, action: ChatAction) -> Result<Option<ChatState>> {
    let flags = w.chat_flags(chat)?;
    let before = match action {
        ChatAction::Pin(on) => {
            w.upsert_chat(chat, None, None, Some(on), None)?;
            ChatState::Pinned(flags.pinned)
        }
        ChatAction::Archive(on) => {
            w.upsert_chat(chat, None, None, None, Some(on))?;
            ChatState::Archived(flags.archived)
        }
        ChatAction::Mute(until) => {
            w.set_muted(chat, until)?;
            ChatState::Muted(flags.muted_until)
        }
        ChatAction::MarkUnread => {
            w.set_read(chat, false)?;
            if flags.unread > 0 {
                return Ok(None);
            }
            ChatState::Read
        }
        ChatAction::Favorite(on) => {
            w.set_favorites(&w.favorites_with(chat, on)?)?;
            ChatState::Favorite(flags.favorite)
        }
        ChatAction::Clear | ChatAction::Delete => return Ok(None),
    };
    Ok(Some(before))
}

fn restore_chat(w: &Writer<'_>, chat: &str, before: ChatState) -> Result<()> {
    match before {
        ChatState::Pinned(on) => w.upsert_chat(chat, None, None, Some(on), None),
        ChatState::Archived(on) => w.upsert_chat(chat, None, None, None, Some(on)),
        ChatState::Muted(until) => w.set_muted(chat, until),
        ChatState::Read => w.set_read(chat, true),
        ChatState::Favorite(on) => w.set_favorites(&w.favorites_with(chat, on)?),
    }
}

async fn chat_action(
    client: Arc<Client>,
    chat: String,
    action: ChatAction,
    last: Option<MessageTarget>,
    favorites: Vec<String>,
    before: Option<ChatState>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let jid: Jid = chat.parse()?;
        // How far the action reaches: up to the newest message we have.
        let range = match &last {
            Some(t) => {
                let (c, sender, id) = addressing(t)?;
                let message = whatsapp_rust::MessageRef::new(&c, id, sender.as_ref(), t.from_me)?;
                Some(whatsapp_rust::message_range(t.ts, None, [(message, t.ts)]))
            }
            None => None,
        };
        let actions = client.chat_actions();
        let keep = whatsapp_rust::ClearChatOptions::default();
        match action {
            ChatAction::Pin(true) => actions.pin_chat(&jid).await?,
            ChatAction::Pin(false) => actions.unpin_chat(&jid).await?,
            ChatAction::Mute(0) => actions.unmute_chat(&jid).await?,
            ChatAction::Mute(-1) => actions.mute_chat(&jid).await?,
            ChatAction::Mute(until) => actions.mute_chat_until(&jid, until).await?,
            ChatAction::Archive(true) => actions.archive_chat(&jid, range).await?,
            ChatAction::Archive(false) => actions.unarchive_chat(&jid, range).await?,
            ChatAction::MarkUnread => actions.mark_chat_as_read(&jid, false, range).await?,
            // Starred messages and downloaded files stay, as the phone's
            // default.
            ChatAction::Clear => actions.clear_chat_with_options(&jid, keep, range).await?,
            ChatAction::Delete => actions.delete_chat(&jid, false, range).await?,
            // One list for the whole account: every change sends all of it.
            ChatAction::Favorite(_) => {
                let mut value = wa::SyncActionValue::default();
                let mut list = wa::sync_action_value::FavoritesAction::default();
                list.favorites = favorites
                    .into_iter()
                    .map(|id| {
                        let mut favorite =
                            wa::sync_action_value::favorites_action::Favorite::default();
                        favorite.id = Some(id);
                        favorite
                    })
                    .collect();
                value.favorites_action = Some(list).into();
                value.timestamp = Some(chrono::Utc::now().timestamp_millis());
                client
                    .send_app_state_action(
                        &whatsapp_rust::wacore::appstate::schemas::FAVORITES,
                        &[],
                        &value,
                    )
                    .await?;
            }
        }
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => {
            // Up to the newest message the range named, or everything.
            let upto = last.map_or_else(|| chrono::Utc::now().timestamp(), |t| t.ts);
            match action {
                ChatAction::Clear => Done::Cleared(chat, upto, false),
                ChatAction::Delete => Done::Cleared(chat, upto, true),
                // Already stored.
                _ => return,
            }
        }
        Err(e) => {
            log::warn!("chat action {action:?} failed: {e:#}");
            if let Some(before) = before {
                let _ = done.send(Done::ChatRestored(chat, before));
            }
            Done::Failed(format!("Couldn't change the chat: {e}"))
        }
    });
}

async fn sync_delete_for_me(client: Arc<Client>, target: MessageTarget) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client
            .chat_actions()
            .delete_message_for_me(&message, true, Some(target.ts))
            .await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not sync a delete-for-me: {e:#}");
    }
}

/// Hand every waiting outbox message to the sender task. Each is marked as
/// attempted first, so a crash can never send it twice.
fn flush_outbox(store: &mut Store, sender: &UnboundedSender<Outgoing>) -> Result<()> {
    for m in store.write(|w| w.outbox_pending())? {
        store.write(|w| w.mark_attempted(m.row))?;
        let row = m.row;
        let _ = sender.send(m);
        // Plugins see what we send as well as what comes in.
        if let Some(crate::store::SentMessage {
            chat,
            id,
            ts,
            kind,
            text,
        }) = store.sent_message(row)?
            && kind != Kind::ViewOnce
        {
            crate::plugins::request(crate::plugins::Request::Message(
                crate::plugins::NewMessage {
                    chat_name: store.chat_name(&chat)?,
                    sender_name: "You".to_owned(),
                    sender: ME.to_owned(),
                    chat,
                    from_me: true,
                    id,
                    ts,
                    kind: kind.as_str().to_owned(),
                    text,
                },
            ));
        }
    }
    Ok(())
}

/// A fresh message id in the same form WhatsApp's own clients use.
fn new_message_id() -> String {
    let mut bytes = [0u8; 9];
    getrandom::fill(&mut bytes).expect("system random source");
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("3EB0{hex}")
}

/// Stop the client and report whether its state was saved cleanly.
async fn stop(running: BotHandle) {
    let report = running.shutdown().await;
    if report.is_clean() {
        log::info!("WhatsApp client stopped cleanly");
    } else {
        log::warn!("WhatsApp client stopped with problems: {report:?}");
    }
}

/// End a call under way, and wait a moment for it to be said.
pub fn hang_up(commands: &UnboundedSender<Command>) {
    let (done, ended) = std::sync::mpsc::channel();
    if commands
        .send(Command::Call(CallCommand::ShutDown(done)))
        .is_ok()
    {
        let _ = ended.recv_timeout(Duration::from_millis(1500));
    }
}

pub(crate) fn wipe(paths: &Paths) -> Result<()> {
    if paths.account.exists() {
        remove_account(&paths.account)?;
    }
    Ok(())
}

#[cfg(unix)]
fn remove_account(account: &std::path::Path) -> std::io::Result<()> {
    std::fs::remove_dir_all(account)
}

/// Windows deletes nothing that is still open: close the window's reader,
/// and give whatever else is finishing a moment.
#[cfg(windows)]
fn remove_account(account: &std::path::Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        crate::ui::close_readers();
        match std::fs::remove_dir_all(account) {
            Err(_) if tries < 50 => std::thread::sleep(Duration::from_millis(100)),
            done => return done,
        }
        tries += 1;
    }
}

fn on_event(
    event: &Event,
    store: &mut Store,
    ui: &UiSender<Update>,
    files: &mut files::Files,
) -> Result<Option<End>> {
    let link = |l: Link| {
        let _ = ui.unbounded_send(Update::Link(l));
    };
    let changed = || {
        let _ = ui.unbounded_send(Update::DataChanged);
    };
    match event {
        Event::PairingQrCode(qr) => link(Link::Pairing {
            qr: Some(qr.code.clone()),
        }),
        Event::PairSuccess(_) => link(Link::Starting),
        Event::Connected(_) => link(Link::Online),
        Event::Disconnected(_) => link(Link::Offline),
        Event::LoggedOut(_) => return Ok(Some(End::LoggedOut)),
        Event::Messages(batch) => {
            let fresh = store.write(|w| {
                let mut fresh = Vec::new();
                for m in batch.messages.iter() {
                    fresh.extend(ingest_live(w, &m.message, &m.info)?);
                }
                Ok(fresh)
            })?;
            changed();
            let mut notices = Vec::new();
            for f in fresh {
                if let Some(emoji) = &f.reaction {
                    notices.extend(store.reaction_notice(&f.chat, &f.id, &f.sender, emoji)?);
                    continue;
                }
                // Status posts tell only the notifications, and only while
                // they are still up.
                if f.chat == crate::store::STATUS {
                    if !f.from_me && chrono::Utc::now().timestamp() - f.ts < 86_400 {
                        notices.extend(store.status_notice(&f.sender, &f.id)?);
                    }
                    continue;
                }
                // Keep intentional deletion events for plugins, but never
                // announce a superseded original from the same batch.
                if batch.messages.len() > 1
                    && f.kind != Kind::Deleted
                    && !store.matches_message(&f.chat, &f.sender, &f.id, f.kind)?
                {
                    continue;
                }
                if let Some((key, message)) = f.once {
                    files.remember(key, message);
                }
                // A deletion is only for plugins: nothing new to announce.
                // Nor for what the phone has read while we were away.
                if !f.from_me
                    && f.kind != Kind::Deleted
                    && !store.write(|w| w.is_read(&f.chat, f.ts))?
                {
                    notices.extend(store.notice(&f.chat, &f.sender, f.kind, f.body.as_deref())?);
                }
                // View-once content never reaches plugins.
                if f.kind != Kind::ViewOnce {
                    crate::plugins::request(crate::plugins::Request::Message(
                        crate::plugins::NewMessage {
                            chat_name: store.chat_name(&f.chat)?,
                            sender_name: if f.from_me {
                                "You".to_owned()
                            } else {
                                store.chat_name(&f.sender)?
                            },
                            chat: f.chat,
                            sender: f.sender,
                            from_me: f.from_me,
                            id: f.id,
                            ts: f.ts,
                            kind: f.kind.as_str().to_owned(),
                            text: f.body,
                        },
                    ));
                }
            }
            if !notices.is_empty() {
                let _ = ui.unbounded_send(Update::Notify(notices));
            }
        }
        Event::DeleteMessageForMeUpdate(d) => {
            let chat = jid(&d.chat_jid);
            let sender = d
                .participant_jid
                .as_ref()
                .map(jid)
                .unwrap_or_else(|| chat.clone());
            store.write(|w| w.hide(&chat, &sender, d.from_me, &d.message_id))?;
            changed();
        }
        Event::StarUpdate(s) => {
            let starred = s.action.starred.unwrap_or(false);
            store.write(|w| w.set_starred(&jid(&s.chat_jid), &s.message_id, starred))?;
            changed();
        }
        Event::MuteUpdate(m) => {
            let until = match (m.action.muted, m.action.mute_end_timestamp) {
                (Some(true), Some(t)) if t != 0 => t,
                (Some(true), _) => -1,
                _ => 0,
            };
            store.write(|w| w.set_muted(&jid(&m.jid), until))?;
        }
        // Ours, from the phone or another device: the chat was read there.
        // Nothing is sent back.
        Event::Receipt(r)
            if r.source.is_from_me
                && matches!(
                    r.r#type,
                    ReceiptType::Read
                        | ReceiptType::ReadSelf
                        | ReceiptType::Played
                        | ReceiptType::PlayedSelf
                ) =>
        {
            let chat = jid(&r.source.chat);
            if matches!(r.r#type, ReceiptType::Played | ReceiptType::PlayedSelf) {
                for id in &r.message_ids {
                    files.forget(&chat, id.as_ref());
                }
            }
            // Status is seen one post at a time, not up to a point.
            if !crate::store::is_update(&chat) {
                let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
                store.write(|w| w.read_elsewhere(&chat, &ids, r.timestamp.as_secs()))?;
                changed();
            }
        }
        Event::Receipt(r) => {
            let status = match r.r#type {
                ReceiptType::Delivered => Status::Delivered,
                ReceiptType::Read => Status::Read,
                ReceiptType::Played => Status::Played,
                _ => return Ok(None),
            };
            if r.source.is_from_me {
                return Ok(None);
            }
            if r.source.is_group || r.source.chat.server == Server::Group {
                // Each member's receipt: ticks move once everyone's are in.
                let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
                let ts = r.timestamp.as_secs();
                store.write(|w| {
                    w.member_receipt(
                        &jid(&r.source.chat),
                        &ids,
                        &jid(&r.source.sender),
                        status,
                        ts,
                    )
                })?;
                changed();
                return Ok(None);
            }
            let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
            store.write(|w| {
                w.peer_receipt(&jid(&r.source.chat), &ids, status, r.timestamp.as_secs())
            })?;
            changed();
        }
        Event::HistorySync(lazy) => {
            if let Some(history) = lazy.get() {
                store.import(|w| ingest_history(w, history))?;
                let _ = ui.unbounded_send(Update::HistoryStored);
                changed();
            }
        }
        Event::ContactUpdate(c) => {
            store.write(|w| {
                let a = &c.action;
                if let (Some(lid), Some(pn)) = (a.lid_jid.as_deref(), a.pn_jid.as_deref()) {
                    w.add_alias(&norm(lid), &norm(pn))?;
                }
                let name = a.full_name.as_deref().or(a.first_name.as_deref());
                w.set_contact(&jid(&c.jid), name, None)
            })?;
            changed();
        }
        Event::PinUpdate(p) => {
            store.write(|w| w.upsert_chat(&jid(&p.jid), None, None, p.action.pinned, None))?;
            changed();
        }
        Event::ArchiveUpdate(a) => {
            store.write(|w| w.upsert_chat(&jid(&a.jid), None, None, None, a.action.archived))?;
            changed();
        }
        Event::ClearChatUpdate(c) => {
            if let Some(upto) = cleared_upto(&c.action.message_range, c.action_timestamp) {
                store.write(|w| w.clear_chat(&jid(&c.jid), upto, false))?;
                changed();
            }
        }
        Event::DeleteChatUpdate(d) => {
            if let Some(upto) = cleared_upto(&d.action.message_range, d.action_timestamp) {
                store.write(|w| w.clear_chat(&jid(&d.jid), upto, true))?;
                changed();
            }
        }
        Event::FavoritesUpdate(f) => {
            let ids: Vec<String> = f
                .action
                .favorites
                .iter()
                .filter_map(|f| f.id.as_deref().map(norm))
                .collect();
            store.write(|w| w.set_favorites(&ids))?;
            changed();
        }
        Event::MarkChatAsReadUpdate(m) => {
            // A full sync replays old marks: each only reaches as far as it
            // did when it was made.
            let made = m.action_timestamp.map(|t| t.as_secs());
            let chat = jid(&m.jid);
            match m.action.read {
                Some(true) => {
                    if let Some(upto) = cleared_upto(&m.action.message_range, m.action_timestamp) {
                        store.write(|w| w.read_upto(&chat, upto, made.unwrap_or(upto)))?;
                        changed();
                    }
                }
                Some(false) => {
                    if let Some(at) = made {
                        store.write(|w| w.marked_unread(&chat, at))?;
                        changed();
                    }
                }
                None => {}
            }
        }
        Event::ServerAck(a) if a.class.as_deref() == Some("message") => {
            if let Some(code) = &a.error {
                log::warn!("server rejected a message (code {code})");
            }
            if store.write(|w| w.server_ack(&a.id, a.error.is_none()))? {
                let _ = ui.unbounded_send(Update::Sent);
            }
            changed();
        }
        // Whether to say so is a setting, which the window knows.
        Event::IdentityChange(c) => {
            let _ = ui.unbounded_send(Update::SecurityChanged(
                jid(&c.user),
                c.lid_user.as_ref().map(jid),
            ));
        }
        Event::UserStatusMuteUpdate(m) => {
            store.write(|w| w.set_status_muted(&jid(&m.jid), m.muted))?;
        }
        _ => {}
    }
    Ok(None)
}

/// Canonical string form of a jid: no device part.
fn jid(j: &Jid) -> String {
    j.to_non_ad_string()
}

/// Same as [`jid`] for jids that arrive as strings.
/// How far a clear, delete or read from another device reaches (unix seconds):
/// the newest message it names, else when it was made. Never a guess, so
/// an old one replayed by a full sync can't take newer messages.
fn cleared_upto(
    range: &whatsapp_rust::waproto::protobuf::MessageField<
        wa::sync_action_value::SyncActionMessageRange,
    >,
    made: Option<whatsapp_rust::wacore::time::Timestamp>,
) -> Option<i64> {
    range
        .as_option()
        .and_then(|r| r.last_message_timestamp)
        .or_else(|| made.map(|t| t.as_secs()))
}

fn norm(s: &str) -> String {
    s.parse::<Jid>()
        .map(|j| j.to_non_ad_string())
        .unwrap_or_else(|_| s.to_owned())
}

/// Chats wasabi doesn't keep: broadcast lists, which reach people as
/// ordinary chats. Status and Channels are kept, see [`crate::store::is_update`].
fn hidden_chat(chat: &str) -> bool {
    chat.ends_with("@broadcast") && chat != crate::store::STATUS
}

fn ingest_live(w: &Writer<'_>, message: &wa::Message, info: &MessageInfo) -> Result<Option<Fresh>> {
    let src = &info.source;
    let chat = jid(&src.chat);
    if hidden_chat(&chat) {
        return Ok(None);
    }
    // The SDK tells us when a linked id and a phone number are the same person.
    for (a, b) in [
        (&Some(src.sender.clone()), &src.sender_alt),
        (&Some(src.chat.clone()), &src.recipient_alt),
    ] {
        if let (Some(a), Some(b)) = (a, b) {
            if a.is_lid() && b.is_pn() {
                w.add_alias(&jid(a), &jid(b))?;
            } else if a.is_pn() && b.is_lid() {
                w.add_alias(&jid(b), &jid(a))?;
            }
        }
    }
    let sender = if src.is_from_me {
        ME.to_owned()
    } else if chat.ends_with("@newsletter") {
        // Posts come from the channel itself, as when fetched.
        chat.clone()
    } else {
        jid(&src.sender)
    };
    if !src.is_from_me && !info.push_name.is_empty() {
        w.set_contact(&sender, None, Some(&info.push_name))?;
    }
    contact::note_timer(w, &chat, message)?;
    let fresh = apply_content(
        w,
        &chat,
        &sender,
        src.is_from_me,
        info.id.as_ref(),
        info.timestamp.as_secs(),
        message,
        if src.is_from_me {
            Status::Sent
        } else {
            Status::Delivered
        },
        true,
    )?;
    // Channel posts don't notify and don't reach plugins. Status only tells
    // of new posts, for the notification.
    Ok(fresh.filter(|f| {
        !crate::store::is_update(&chat)
            || (chat == crate::store::STATUS && f.kind != Kind::Deleted && f.reaction.is_none())
    }))
}

fn ingest_history(w: &Writer<'_>, h: &wa::HistorySync) -> Result<()> {
    for m in &h.phone_number_to_lid_mappings {
        if let (Some(pn), Some(lid)) = (m.pn_jid.as_deref(), m.lid_jid.as_deref()) {
            w.add_alias(&norm(lid), &norm(pn))?;
        }
    }
    for p in &h.pushnames {
        if let Some(id) = p.id.as_deref() {
            w.set_contact(&norm(id), None, p.pushname.as_deref())?;
        }
    }
    for conv in &h.conversations {
        let chat = norm(&conv.id);
        if hidden_chat(&chat) {
            continue;
        }
        // Older pages must not undo current mute, archive or unread state.
        if h.sync_type != wa::history_sync::HistorySyncType::OnDemand {
            let newest = conv
                .messages
                .iter()
                .filter_map(|m| m.message.as_option()?.message_timestamp)
                .max()
                .or(conv.conversation_timestamp)
                .map_or(i64::MAX, |t| t as i64);
            let unread = conv
                .unread_count
                .map(|n| w.history_unread(&chat, n, newest))
                .transpose()?;
            w.upsert_chat(
                &chat,
                conv.name.as_deref(),
                unread,
                conv.pinned.map(|p| p > 0),
                conv.archived,
            )?;
            if let Some(secs) = conv.ephemeral_expiration {
                w.set_timer(&chat, secs)?;
            }
        }
        for hm in &conv.messages {
            let Some(info) = hm.message.as_option() else {
                continue;
            };
            let Some(key) = info.key.as_option() else {
                continue;
            };
            let (Some(id), Some(message)) = (key.id.as_deref(), info.message.as_option()) else {
                continue;
            };
            let from_me = key.from_me.unwrap_or(false);
            let sender = if from_me {
                ME.to_owned()
            } else {
                info.participant
                    .as_deref()
                    .or(key.participant.as_deref())
                    .map(norm)
                    .unwrap_or_else(|| chat.clone())
            };
            if !from_me && let Some(name) = info.push_name.as_deref() {
                w.set_contact(&sender, None, Some(name))?;
            }
            let ts = info.message_timestamp.unwrap_or(0) as i64;
            // Before the message, which may be past its time.
            if let Some(kept) = info.keep_in_chat.as_option()
                && let Some(keep) = expiry::keeps(kept.keep_type)
            {
                let at = kept.server_timestamp_ms.or(kept.client_timestamp_ms);
                w.keep(&chat, id, keep, at.unwrap_or(ts * 1000))?;
            }
            apply_content(
                w,
                &chat,
                &sender,
                from_me,
                id,
                ts,
                message,
                history_status(info),
                false,
            )?;
            if info.starred == Some(true) {
                w.set_starred(&chat, id, true)?;
            }
            // Who in the group has it, as the phone knew at the time.
            if from_me && chat.ends_with("@g.us") {
                for r in &info.user_receipt {
                    let ids = [id.to_owned()];
                    let member = norm(&r.user_jid);
                    for (status, ts) in [
                        (Status::Delivered, r.receipt_timestamp),
                        (Status::Read, r.read_timestamp),
                        (Status::Played, r.played_timestamp),
                    ] {
                        if let Some(ts) = ts.filter(|&ts| ts > 0) {
                            w.member_receipt(&chat, &ids, &member, status, ts)?;
                        }
                    }
                }
            }
            // Votes on this poll as of the sync, already decrypted.
            if !info.poll_updates.is_empty()
                && let Some(options) = poll_options(message)
            {
                for u in &info.poll_updates {
                    let Some(vk) = u.poll_update_message_key.as_option() else {
                        continue;
                    };
                    let voter = match vk.participant.as_deref() {
                        _ if vk.from_me.unwrap_or(false) => ME.to_owned(),
                        Some(p) => norm(p),
                        None => chat.clone(),
                    };
                    let hashes = u
                        .vote
                        .as_option()
                        .map(|v| v.selected_options.clone())
                        .unwrap_or_default();
                    w.poll_vote(
                        &chat,
                        id,
                        &voter,
                        u.sender_timestamp_ms.unwrap_or(ts * 1000),
                        &chosen(&options, &hashes),
                    )?;
                }
            }
            // Reactions to this message, from anyone, as of the sync.
            for r in &info.reactions {
                let Some(rk) = r.key.as_option() else {
                    continue;
                };
                let reactor_is_me = rk.from_me.unwrap_or(false);
                let reactor = match rk.participant.as_deref() {
                    _ if reactor_is_me => ME.to_owned(),
                    Some(p) => norm(p),
                    None => chat.clone(),
                };
                w.react(
                    &chat,
                    id,
                    &reactor,
                    reactor_is_me,
                    r.text.as_deref().unwrap_or(""),
                    r.sender_timestamp_ms.unwrap_or(ts * 1000),
                )?;
            }
        }
        // The snapshot's count may be older than a read we already know of.
        w.clamp_unread(&w.resolve(&chat)?)?;
    }
    Ok(())
}

fn history_status(info: &wa::WebMessageInfo) -> Status {
    use wa::web_message_info::Status as S;
    match info.status {
        Some(S::ServerAck) => Status::Sent,
        Some(S::DeliveryAck) => Status::Delivered,
        Some(S::Read) => Status::Read,
        Some(S::Played) => Status::Played,
        Some(S::Error) => Status::Failed,
        _ => Status::Queued,
    }
}

/// The words of a call WhatsApp itself recorded.
fn call_line(log: &wa::message::CallLogMessage, from_me: bool) -> String {
    use crate::calls::Outcome;
    use wa::message::call_log_message::CallOutcome;
    let seconds = log.duration_secs.unwrap_or(0).clamp(0, u32::MAX.into()) as u32;
    let outcome = match log.call_outcome {
        Some(CallOutcome::MISSED) if from_me => Outcome::NoAnswer,
        Some(CallOutcome::MISSED | CallOutcome::SILENCED_BY_DND)
        | Some(CallOutcome::SILENCED_UNKNOWN_CALLER) => Outcome::Missed,
        Some(CallOutcome::FAILED) => Outcome::Failed,
        Some(CallOutcome::REJECTED) => Outcome::Declined,
        Some(CallOutcome::ACCEPTED_ELSEWHERE) => Outcome::Elsewhere,
        _ => Outcome::Answered(seconds),
    };
    crate::calls::describe(log.is_video == Some(true), outcome)
}

#[allow(clippy::too_many_arguments)]
fn apply_content(
    w: &Writer<'_>,
    chat: &str,
    sender: &str,
    from_me: bool,
    msg_id: &str,
    ts: i64,
    message: &wa::Message,
    status: Status,
    live: bool,
) -> Result<Option<Fresh>> {
    match classify(message) {
        Content::Show(kind, mut body) => {
            // A call of ours that nobody took reads differently from one
            // we missed.
            if kind == Kind::Call
                && from_me
                && let Some(log) = message.call_log_messsage.as_option()
            {
                body = Some(call_line(log, true));
            }
            let new = w.insert_message(&NewMessage {
                chat_jid: chat.to_owned(),
                sender_jid: sender.to_owned(),
                msg_id: msg_id.to_owned(),
                from_me,
                ts,
                kind,
                body: body.clone(),
                status,
                count_unread: live,
                quote: (kind != Kind::ViewOnce)
                    .then(|| quote_of(message))
                    .flatten(),
                forwarded: {
                    use whatsapp_rust::wacore::proto_helpers::MessageExt;
                    message.is_forwarded()
                },
                raw: stored_bytes(message),
            })?;
            if kind == Kind::Poll
                && let Some((options, selectable)) = poll_def(message)
            {
                w.set_poll_options(chat, msg_id, &options, selectable)?;
            }
            if new && live {
                let once = if kind == Kind::ViewOnce {
                    w.once_key(chat, sender, msg_id)?
                        .map(|key| (key, Box::new(message.clone())))
                } else {
                    None
                };
                return Ok(Some(Fresh {
                    from_me,
                    once,
                    chat: w.resolve(chat)?,
                    sender: w.resolve(sender)?,
                    id: msg_id.to_owned(),
                    ts,
                    kind,
                    body,
                    reaction: None,
                }));
            }
        }
        Content::Revoke(target) => {
            // Admins can delete someone else's message: the key names the author.
            let (author, author_is_me) = target.author(sender, from_me);
            let author_is_me = author_is_me || w.is_me(&author)?;
            // What it said, read before it goes, for plugins: only when
            // someone else deletes it while we're here to see.
            let was = if live && !from_me {
                w.revocable(chat, &author, author_is_me, &target.id)?
            } else {
                None
            };
            w.revoke(chat, &author, author_is_me, &target.id)?;
            if let Some((ts, body)) = was {
                return Ok(Some(Fresh {
                    from_me: author_is_me,
                    once: None,
                    chat: w.resolve(chat)?,
                    sender: if author_is_me {
                        ME.to_owned()
                    } else {
                        w.resolve(&author)?
                    },
                    id: target.id,
                    ts,
                    kind: Kind::Deleted,
                    body,
                    reaction: None,
                }));
            }
        }
        Content::Edit(target, body) => {
            let (author, author_is_me) = target.author(sender, from_me);
            w.edit(chat, &author, author_is_me, &target.id, &body)?;
        }
        Content::Pin { id, secs, ts_ms } => {
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            let until = secs.map(|s| ts_ms / 1000 + i64::from(s));
            w.set_pin(chat, &id, ts_ms, until)?;
        }
        Content::Keep { id, keep, ts_ms } => {
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            w.keep(chat, &id, keep, ts_ms)?;
        }
        Content::React { id, emoji, ts_ms } => {
            // Reactions without a time sort by when the message was sent.
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            let new = w.react(chat, &id, sender, from_me, &emoji, ts_ms)?;
            if new && live && !from_me {
                return Ok(Some(Fresh {
                    from_me,
                    once: None,
                    chat: w.resolve(chat)?,
                    sender: w.resolve(sender)?,
                    id,
                    ts,
                    kind: Kind::Text,
                    body: None,
                    reaction: Some(emoji),
                }));
            }
        }
        Content::Vote {
            poll_id,
            payload,
            iv,
            ts_ms,
        } => {
            // Opened later, once the poll is known: see open_votes.
            w.pend_poll_vote(&PendingVote {
                chat_jid: chat.to_owned(),
                poll_id,
                voter: if from_me {
                    ME.to_owned()
                } else {
                    sender.to_owned()
                },
                ts_ms: if ts_ms > 0 { ts_ms } else { ts * 1000 },
                payload,
                iv,
            })?;
        }
        Content::Skip => {}
    }
    Ok(None)
}

/// A poll's options, in order, if this is a poll.
fn poll_options(message: &wa::Message) -> Option<Vec<String>> {
    poll_def(message).map(|(options, _)| options)
}

/// A poll's options and how many each voter may choose (0 for any).
fn poll_def(message: &wa::Message) -> Option<(Vec<String>, u32)> {
    let base = message.get_base_message();
    [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
    ]
    .into_iter()
    .find_map(|p| p.as_option())
    .map(|p| {
        let options = p
            .options
            .iter()
            .map(|o| o.option_name.clone().unwrap_or_default())
            .collect();
        (options, p.selectable_options_count.unwrap_or(0))
    })
}

/// Which options, by number, a vote's option hashes stand for.
fn chosen(options: &[String], hashes: &[Vec<u8>]) -> Vec<usize> {
    use whatsapp_rust::wacore::poll::compute_option_hash;
    options
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            let hash = compute_option_hash(name);
            hashes.iter().any(|h| h.as_slice() == hash.as_slice())
        })
        .map(|(ix, _)| ix)
        .collect()
}

async fn create_poll(
    client: Arc<Client>,
    chat: String,
    question: String,
    options: Vec<String>,
    multiple: bool,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let to: Jid = chat.parse()?;
        let created = client
            .polls()
            .create(to, &question, &options, if multiple { 0 } else { 1 })
            .await?;
        let sent = created.send_result();
        // Keep the secret with our copy: opening votes needs it.
        let mut message = (*sent.message).clone();
        let context = message.message_context_info.get_or_insert_default();
        if context.message_secret.is_none() {
            context.message_secret = Some(created.secret().as_bytes().to_vec());
        }
        anyhow::Ok((Arc::new(message), sent.message_id.as_str().to_owned()))
    }
    .await;
    let _ = done.send(match result {
        Ok((message, id)) => Done::PollSent(chat, message, id),
        Err(e) => {
            log::warn!("could not create a poll: {e:#}");
            Done::Failed(format!("Couldn't send the poll: {e}"))
        }
    });
}

async fn send_vote(
    client: Arc<Client>,
    target: MessageTarget,
    poll: PollSource,
    choices: Vec<usize>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&poll.raw)
            .context("stored poll is unreadable")?;
        let options = poll_options(&message).context("not a poll")?;
        let secret = message
            .message_context_info
            .as_option()
            .and_then(|c| c.message_secret.clone())
            .context("poll has no secret")?;
        let own = client.pn().context("own id unknown")?;
        let creator: Jid = if poll.from_me {
            own
        } else {
            poll.creator.parse()?
        };
        let names: Vec<String> = choices
            .iter()
            .filter_map(|&ix| options.get(ix).cloned())
            .collect();
        client
            .polls()
            .vote_raw(
                target.chat_jid.parse::<Jid>()?,
                &target.msg_id,
                &creator,
                &secret,
                &names,
            )
            .await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Voted(
            PendingVote {
                chat_jid: target.chat_jid,
                poll_id: target.msg_id,
                voter: ME.to_owned(),
                ts_ms: chrono::Utc::now().timestamp_millis(),
                payload: Vec::new(),
                iv: Vec::new(),
            },
            choices,
        ),
        Err(e) => {
            log::warn!("could not vote: {e:#}");
            Done::Failed(format!("Couldn't send your vote: {e}"))
        }
    });
}

/// Decrypt the votes whose polls are now known, each on its own task.
fn open_votes(store: &mut Store, client: &Arc<Client>, done: &UnboundedSender<Done>) -> Result<()> {
    for (vote, poll) in store.write(|w| w.take_poll_votes())? {
        tokio::spawn(open_vote(client.clone(), vote, poll, done.clone()));
    }
    Ok(())
}

async fn open_vote(
    client: Arc<Client>,
    vote: PendingVote,
    poll: PollSource,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&poll.raw)
            .context("stored poll is unreadable")?;
        let options = poll_options(&message).context("not a poll")?;
        let secret = message
            .message_context_info
            .as_option()
            .and_then(|c| c.message_secret.clone())
            .context("poll has no secret")?;
        let own = client.pn().context("own id unknown")?;
        let creator: Jid = if poll.from_me {
            own.clone()
        } else {
            poll.creator.parse()?
        };
        let voter: Jid = if vote.voter == ME {
            own
        } else {
            vote.voter.parse()?
        };
        let hashes = client
            .polls()
            .decrypt_vote_raw(
                whatsapp_rust::PollVoteCiphertext {
                    enc_payload: &vote.payload,
                    enc_iv: &vote.iv,
                },
                &secret,
                &vote.poll_id,
                &creator,
                &voter,
            )
            .await?;
        anyhow::Ok(chosen(&options, &hashes))
    }
    .await;
    match result {
        Ok(choices) => {
            let _ = done.send(Done::Voted(vote, choices));
        }
        Err(e) => log::warn!("could not open a poll vote: {e:#}"),
    }
}

/// What a reply quotes, if this message is one.
fn quote_of(message: &wa::Message) -> Option<NewQuote> {
    let context = message.context_info()?;
    let msg_id = context.stanza_id.clone().filter(|id| !id.is_empty())?;
    let preview = match context.quoted_message.as_option().map(classify) {
        Some(Content::Show(kind, body)) => crate::store::preview(kind, body.as_deref()),
        _ => "Message".to_owned(),
    };
    Some(NewQuote {
        msg_id,
        sender: context.participant.as_deref().map(norm),
        preview,
        // Only a group's message can be answered in another chat.
        chat: context
            .remote_jid
            .as_deref()
            .map(norm)
            .filter(|chat| chat.ends_with("@g.us")),
    })
}

/// What a protocol message points at.
struct Target {
    id: String,
    /// The target was written by whoever sent this revoke or edit.
    by_sender: bool,
    participant: Option<String>,
}

impl Target {
    fn from_key(key: &wa::MessageKey) -> Option<Target> {
        Some(Target {
            id: key.id.clone()?,
            by_sender: key.from_me.unwrap_or(false),
            participant: key.participant.as_deref().map(norm),
        })
    }

    /// The original author: named in the key for group admin actions,
    /// otherwise whoever sent the revoke or edit.
    fn author(&self, sender: &str, from_me: bool) -> (String, bool) {
        match &self.participant {
            Some(p) if !self.by_sender => (p.clone(), false),
            _ => (sender.to_owned(), from_me),
        }
    }
}

/// How long a pin lasts when its message doesn't say: WhatsApp's default.
const DEFAULT_PIN_SECS: u32 = 7 * 24 * 60 * 60;

enum Content {
    Show(Kind, Option<String>),
    Revoke(Target),
    Edit(Target, String),
    /// A message pinned in its chat for this many seconds, or unpinned
    /// (None), at this time in milliseconds.
    Pin {
        id: String,
        secs: Option<u32>,
        ts_ms: i64,
    },
    /// A reaction to the message with this id. An empty emoji removes it.
    React {
        id: String,
        emoji: String,
        ts_ms: i64,
    },
    /// Someone keeps a message that would disappear, or no longer does.
    Keep {
        id: String,
        keep: bool,
        ts_ms: i64,
    },
    /// An encrypted vote on the poll with this id.
    Vote {
        poll_id: String,
        payload: Vec<u8>,
        iv: Vec<u8>,
        ts_ms: i64,
    },
    Skip,
}

/// The SDK follows device and ephemeral envelopes for legacy view-once
/// wrappers. A media item may itself be inside an album or another envelope.
fn is_once(m: &wa::Message) -> bool {
    if m.is_view_once()
        || m.get_base_message()
            .ptv_message
            .as_option()
            .is_some_and(|v| v.view_once == Some(true))
    {
        return true;
    }
    macro_rules! nested {
        ($($field:ident),+) => {
            $(m.$field.as_option().and_then(|w|w.message.as_option()).is_some_and(is_once))||+
        };
    }
    nested!(
        device_sent_message,
        ephemeral_message,
        associated_child_message,
        document_with_caption_message,
        group_mentioned_message,
        bot_invoke_message,
        poll_creation_option_image_message,
        event_cover_image,
        group_status_message,
        group_status_message_v2,
        group_status_mention_message,
        status_add_yours,
        status_mention_message,
        question_message,
        question_reply_message,
        spoiler_message,
        lottie_sticker_message,
        audio_sticker_message,
        limit_sharing_message,
        newsletter_admin_profile_message,
        newsletter_admin_profile_message_v2,
        poll_creation_message_v4,
        bot_forwarded_message,
        edited_message
    )
}

/// A reply can carry a full copy of another message in its context.
fn contains_once(message: &wa::Message) -> bool {
    let mut current = Some(message);
    while let Some(m) = current {
        if is_once(m) {
            return true;
        }
        current = m.context_info().and_then(|c| c.quoted_message.as_option());
    }
    false
}

fn stored_bytes(message: &wa::Message) -> Option<Vec<u8>> {
    (!contains_once(message)).then(|| waproto::protobuf::Message::encode_to_vec(message))
}

fn classify(message: &wa::Message) -> Content {
    use wa::message::protocol_message::Type;

    if is_once(message) {
        return Content::Show(Kind::ViewOnce, None);
    }

    let base = message.get_base_message();
    if let Some(pm) = base.protocol_message.as_option() {
        let target = pm.key.as_option().and_then(Target::from_key);
        return match (pm.r#type, target) {
            (Some(Type::Revoke), Some(t)) => Content::Revoke(t),
            (Some(Type::MessageEdit), Some(t)) => {
                let body = pm.edited_message.as_option().and_then(text_of);
                body.map_or(Content::Skip, |b| Content::Edit(t, b))
            }
            _ => Content::Skip,
        };
    }

    let owned = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(text) = base.text_content() {
        return Content::Show(Kind::Text, Some(text.to_owned()));
    }
    if let Some(m) = base.image_message.as_option() {
        return Content::Show(Kind::Image, owned(m.caption.as_deref()));
    }
    if let Some(m) = base.video_message.as_option() {
        return Content::Show(Kind::Video, owned(m.caption.as_deref()));
    }
    // Round video notes.
    if let Some(m) = base.ptv_message.as_option() {
        return Content::Show(Kind::Video, owned(m.caption.as_deref()));
    }
    if let Some(m) = base.audio_message.as_option() {
        let kind = if m.ptt.unwrap_or(false) {
            Kind::Voice
        } else {
            Kind::Audio
        };
        return Content::Show(kind, None);
    }
    if let Some(m) = base.document_message.as_option() {
        return Content::Show(
            Kind::Document,
            owned(m.caption.as_deref()).or_else(|| owned(m.file_name.as_deref())),
        );
    }
    if base.sticker_message.is_set() || base.lottie_sticker_message.is_set() {
        return Content::Show(Kind::Sticker, None);
    }
    if base.contact_message.is_set() || base.contacts_array_message.is_set() {
        return Content::Show(Kind::Contact, vcard::summary(&vcard::shared(base)));
    }
    if let Some(m) = base.location_message.as_option() {
        return Content::Show(Kind::Location, owned(m.name.as_deref()));
    }
    if base.live_location_message.is_set() {
        return Content::Show(Kind::Location, None);
    }
    for poll in [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
    ] {
        if let Some(p) = poll.as_option() {
            return Content::Show(Kind::Poll, owned(p.name.as_deref()));
        }
    }
    if let Some(m) = base.event_message.as_option() {
        return Content::Show(Kind::Event, owned(m.name.as_deref()));
    }
    if let Some(log) = base.call_log_messsage.as_option() {
        return Content::Show(Kind::Call, Some(call_line(log, false)));
    }
    if let Some(m) = base.group_invite_message.as_option() {
        let name = m.group_name.as_deref().unwrap_or("a group");
        return Content::Show(Kind::Text, Some(format!("Invitation to join {name}")));
    }
    // Messages from businesses and bots, and the answers to them.
    if let Some(business) = interactive::read(base) {
        let kind = match interactive::header_media(base) {
            Some(m) if m.image_message.is_set() => Kind::Image,
            Some(m) if m.video_message.is_set() => Kind::Video,
            Some(_) => Kind::Document,
            None => Kind::Text,
        };
        return Content::Show(kind, business.body);
    }
    if let Some(text) = interactive::reply_text(base) {
        return Content::Show(Kind::Text, Some(text));
    }
    if let Some(p) = base.pin_in_chat_message.as_option() {
        use wa::message::pin_in_chat_message::Type;
        let id = p.key.as_option().and_then(|k| k.id.clone());
        // The duration rides on the message that carries the pin.
        let secs = [message, base]
            .iter()
            .find_map(|m| {
                m.message_context_info
                    .as_option()
                    .and_then(|c| c.message_add_on_duration_in_secs)
            })
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_PIN_SECS);
        return match (id, p.r#type) {
            (Some(id), Some(Type::PinForAll)) => Content::Pin {
                id,
                secs: Some(secs),
                ts_ms: p.sender_timestamp_ms.unwrap_or(0),
            },
            (Some(id), Some(Type::UnpinForAll)) => Content::Pin {
                id,
                secs: None,
                ts_ms: p.sender_timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    if let Some(k) = base.keep_in_chat_message.as_option() {
        let id = k.key.as_option().and_then(|k| k.id.clone());
        return match (id, expiry::keeps(k.keep_type)) {
            (Some(id), Some(keep)) => Content::Keep {
                id,
                keep,
                ts_ms: k.timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    if let Some(r) = base.reaction_message.as_option() {
        let id = r.key.as_option().and_then(|k| k.id.clone());
        return match id {
            Some(id) => Content::React {
                id,
                emoji: r.text.clone().unwrap_or_default(),
                ts_ms: r.sender_timestamp_ms.unwrap_or(0),
            },
            None => Content::Skip,
        };
    }
    if let Some(u) = base.poll_update_message.as_option() {
        let poll_id = u
            .poll_creation_message_key
            .as_option()
            .and_then(|k| k.id.clone());
        let vote = u.vote.as_option();
        return match (
            poll_id,
            vote.and_then(|v| v.enc_payload.clone()),
            vote.and_then(|v| v.enc_iv.clone()),
        ) {
            (Some(poll_id), Some(payload), Some(iv)) => Content::Vote {
                poll_id,
                payload,
                iv,
                ts_ms: u.sender_timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    // Bookkeeping that isn't a message of its own: encrypted reactions (from
    // announcement groups), poll votes, pins, album headers,
    // encrypted edits and key material.
    if base.enc_reaction_message.is_set()
        || base.poll_update_message.is_set()
        || base.pin_in_chat_message.is_set()
        || base.album_message.is_set()
        || base.secret_encrypted_message.is_set()
        || base.enc_event_response_message.is_set()
        || base.enc_comment_message.is_set()
        || base.message_history_notice.is_set()
        || base.group_root_key_share.is_set()
        || base.root_secret_distribute_message.is_set()
        || base.sticker_sync_rmr_message.is_set()
        || is_only_noise(base)
    {
        return Content::Skip;
    }
    log::info!(
        "unsupported message type (proto fields {:?})",
        top_level_fields(&waproto::protobuf::Message::encode_to_vec(base))
    );
    Content::Show(Kind::Unsupported, None)
}

/// The top-level protobuf field numbers present in an encoded message. Used
/// to log which message types wasabi doesn't handle yet, without logging any
/// content.
fn top_level_fields(mut bytes: &[u8]) -> Vec<u64> {
    fn varint(b: &mut &[u8]) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = b.split_first()?;
            *b = rest;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut fields = Vec::new();
    while let Some(tag) = varint(&mut bytes) {
        fields.push(tag >> 3);
        let skip = match tag & 7 {
            0 => varint(&mut bytes).map(|_| 0),
            1 => Some(8),
            2 => varint(&mut bytes).map(|n| n as usize),
            5 => Some(4),
            _ => None,
        };
        match skip {
            Some(n) if n <= bytes.len() => bytes = &bytes[n..],
            _ => break,
        }
    }
    fields
}

fn text_of(m: &wa::Message) -> Option<String> {
    m.text_content()
        .or_else(|| m.get_caption())
        .map(str::to_owned)
}

/// True when a message carries nothing but delivery metadata.
fn is_only_noise(m: &wa::Message) -> bool {
    let mut rest = m.clone();
    rest.message_context_info = Default::default();
    rest.sender_key_distribution_message = Default::default();
    rest == wa::Message::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Who a deletion is reported for, and what goes.
    #[test]
    fn plugins_hear_of_deletions_by_others_once() {
        use waproto::protobuf::MessageField;
        const DM: &str = "123@s.whatsapp.net";
        const GROUP: &str = "55-66@g.us";
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        let info = |chat: &str, sender: &str, mine: bool, id: &str, ts: i64| {
            let mut info = MessageInfo::default();
            info.source.chat = chat.parse().unwrap();
            info.source.sender = sender.parse().unwrap();
            info.source.is_from_me = mine;
            info.id = id.into();
            info.timestamp = whatsapp_rust::wacore::time::from_secs_or_now(ts);
            info
        };
        let revoke = |id: &str, mine: bool, participant: Option<&str>| {
            let mut key = wa::MessageKey::default();
            key.id = Some(id.into());
            key.from_me = Some(mine);
            key.participant = participant.map(str::to_owned);
            let mut pm = wa::message::ProtocolMessage::default();
            pm.key = MessageField::some(key);
            pm.r#type = Some(wa::message::protocol_message::Type::Revoke);
            let mut m = wa::Message::default();
            m.protocol_message = MessageField::some(pm);
            m
        };
        let mut live = |message: &wa::Message, info: &MessageInfo| {
            db.write(|w| ingest_live(w, message, info)).unwrap()
        };
        let text = wa::Message::text("secret");

        // Someone else deletes their own: reported with the original's
        // details and text, then never again.
        live(&text, &info(DM, DM, false, "a", 10));
        let gone = live(&revoke("a", true, None), &info(DM, DM, false, "r1", 20)).unwrap();
        assert_eq!(
            (gone.chat.as_str(), gone.sender.as_str(), gone.id.as_str()),
            (DM, DM, "a")
        );
        assert_eq!(
            (gone.ts, gone.from_me, gone.kind, gone.body.as_deref()),
            (10, false, Kind::Deleted, Some("secret"))
        );
        assert!(live(&revoke("a", true, None), &info(DM, DM, false, "r2", 21)).is_none());

        // I delete mine, from the phone: not reported.
        live(&text, &info(DM, DM, true, "b", 30));
        assert!(live(&revoke("b", true, None), &info(DM, DM, true, "r3", 31)).is_none());

        // View-once is never kept, so never reported.
        let mut image = wa::message::ImageMessage::default();
        image.view_once = Some(true);
        let mut once = wa::Message::default();
        once.image_message = MessageField::some(image);
        live(&once, &info(DM, DM, false, "c", 40));
        assert!(live(&revoke("c", true, None), &info(DM, DM, false, "r4", 41)).is_none());

        // Status posts stay out of plugins.
        let status = crate::store::STATUS;
        live(&text, &info(status, DM, false, "d", 50));
        assert!(live(&revoke("d", true, None), &info(status, DM, false, "r5", 51)).is_none());

        // Never received.
        assert!(live(&revoke("e", true, None), &info(DM, DM, false, "r6", 60)).is_none());

        // A group admin deletes someone's message: the author's, not theirs.
        let author = "777@s.whatsapp.net";
        let admin = "888@s.whatsapp.net";
        live(&text, &info(GROUP, author, false, "f", 70));
        let gone = live(
            &revoke("f", false, Some(author)),
            &info(GROUP, admin, false, "r7", 71),
        )
        .unwrap();
        assert_eq!((gone.sender.as_str(), gone.ts), (author, 70));

        // ...or mine, named by either of my addresses.
        drop(live);
        db.write(|w| {
            w.set_meta("own_pn", "555@s.whatsapp.net")?;
            w.set_meta("own_lid", "999@lid")
        })
        .unwrap();
        let mut live = |message: &wa::Message, info: &MessageInfo| {
            db.write(|w| ingest_live(w, message, info)).unwrap()
        };
        for (id, me) in [("h", "555@s.whatsapp.net"), ("i", "999@lid")] {
            live(&text, &info(GROUP, me, true, id, 72));
            let gone = live(
                &revoke(id, false, Some(me)),
                &info(GROUP, admin, false, id, 73),
            );
            let gone = gone.unwrap();
            assert_eq!((gone.sender.as_str(), gone.from_me), (ME, true));
            assert_eq!(gone.body.as_deref(), Some("secret"));
        }

        // Deleted by history sync or an older page (not live): silent.
        live(&text, &info(DM, DM, false, "g", 80));
        let quiet = db
            .write(|w| {
                apply_content(
                    w,
                    DM,
                    DM,
                    false,
                    "r8",
                    81,
                    &revoke("g", true, None),
                    Status::Delivered,
                    false,
                )
            })
            .unwrap();
        assert!(quiet.is_none());

        // However it was reported, nothing of the originals is left.
        let left = db.messages(DM, None, 50).unwrap();
        for id in ["a", "b", "g"] {
            let m = left.iter().find(|m| m.msg_id == id).unwrap();
            assert_eq!((m.kind, m.body.as_deref()), (Kind::Deleted, None), "{id}");
        }
        let left = db.messages(GROUP, None, 50).unwrap();
        assert_eq!(left.len(), 3);
        assert!(
            left.iter()
                .all(|m| m.kind == Kind::Deleted && m.body.is_none())
        );
    }

    /// Deleting leaves unread counts alone, and takes what plugins made of
    /// the text with it, but not what they say about the deletion.
    #[test]
    fn a_deletion_replaces_what_plugins_showed() {
        use crate::plugins::Shown;
        const DM: &str = "123@s.whatsapp.net";
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        db.write(|w| {
            let m = wa::Message::text("secret");
            apply_content(w, DM, DM, false, "a", 10, &m, Status::Delivered, true)?;
            w.plugin_shown(DM, DM, "a", "Upper", &Shown::Replace("SECRET".into()))
        })
        .unwrap();
        let unread = db.chats().unwrap()[0].unread;
        db.write(|w| {
            w.revoke(DM, DM, false, "a")?;
            w.plugin_shown(DM, DM, "a", "Keep", &Shown::Note("Deleted: secret".into()))?;
            // The same deletion again.
            w.revoke(DM, DM, false, "a")?;
            assert!(w.is_deleted(DM, DM, "a")?);
            Ok(())
        })
        .unwrap();
        assert_eq!(db.chats().unwrap()[0].unread, unread);
        let view = db.messages(DM, None, 5).unwrap()[0].plugin.clone().unwrap();
        assert_eq!(view.replaced, None);
        assert_eq!(view.notes, [("Deleted: secret".into(), "Keep".into())]);
    }

    #[test]
    fn chat_changes_show_at_once_and_can_be_put_back() {
        let chat = "123@s.whatsapp.net";
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        db.write(|w| {
            w.upsert_chat(chat, Some("Asha"), Some(0), None, Some(true))?;
            w.set_muted(chat, 5_000)?;
            let start = w.chat_flags(chat)?;
            for action in [
                ChatAction::Mute(-1),
                ChatAction::Mute(0),
                ChatAction::Pin(true),
                ChatAction::Archive(false),
                ChatAction::Favorite(true),
                ChatAction::MarkUnread,
            ] {
                let before = change_chat(w, chat, action)?.unwrap();
                assert_ne!(w.chat_flags(chat)?, start, "{action:?} shows");
                restore_chat(w, chat, before)?;
                assert_eq!(w.chat_flags(chat)?, start, "{action:?} is undone");
            }
            // Marking an unread chat unread changes nothing, so a failure
            // mustn't mark it read. What can't be undone waits.
            w.upsert_chat(chat, None, Some(3), None, None)?;
            assert_eq!(change_chat(w, chat, ChatAction::MarkUnread)?, None);
            assert_eq!(change_chat(w, chat, ChatAction::Clear)?, None);
            assert_eq!(w.chat_flags(chat)?.unread, 3);
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn older_pages_preserve_current_chat_settings_and_do_not_duplicate_messages() {
        use waproto::protobuf::MessageField;
        let chat = "123@s.whatsapp.net";
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        db.write(|w| {
            w.upsert_chat(chat, Some("Current"), Some(3), Some(true), Some(true))?;
            w.queue_text(chat, "now", "latest", 20, None)
        })
        .unwrap();
        let before = db.chats().unwrap();

        let mut key = wa::MessageKey::default();
        key.id = Some("old".into());
        key.from_me = Some(false);
        let mut info = wa::WebMessageInfo::default();
        info.message_timestamp = Some(10);
        info.key = MessageField::some(key);
        info.message = MessageField::some(wa::Message::text("earlier"));
        let mut entry = wa::HistorySyncMsg::default();
        entry.message = MessageField::some(info);
        let mut conv = wa::Conversation::default();
        conv.id = chat.into();
        conv.name = Some("Old name".into());
        conv.unread_count = Some(0);
        conv.archived = Some(false);
        conv.pinned = Some(0);
        conv.messages.push(entry);
        let mut page = wa::HistorySync::default();
        page.sync_type = wa::history_sync::HistorySyncType::OnDemand;
        page.conversations.push(conv);
        for _ in 0..2 {
            db.write(|w| ingest_history(w, &page)).unwrap();
        }
        assert_eq!(db.chats().unwrap(), before);
        let rows = db.messages(chat, None, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].msg_id, "old");
        assert_eq!(rows[1].msg_id, "now");
    }

    #[test]
    fn whatsapps_call_records_say_how_the_call_went() {
        use wa::message::call_log_message::CallOutcome;
        let mut log = wa::message::CallLogMessage::default();
        log.call_outcome = Some(CallOutcome::MISSED);
        assert_eq!(call_line(&log, false), "Missed voice call");
        assert_eq!(call_line(&log, true), "Voice call · No answer");
        log.call_outcome = Some(CallOutcome::CONNECTED);
        log.duration_secs = Some(75);
        log.is_video = Some(true);
        assert_eq!(call_line(&log, false), "Video call · 1:15");
    }

    #[test]
    fn plain_text_is_shown() {
        let m = wa::Message::text("hello");
        assert!(matches!(classify(&m), Content::Show(Kind::Text, Some(t)) if t == "hello"));
    }

    #[test]
    fn reads_top_level_field_numbers() {
        // field 1 (string "hi"), field 35 (varint 1)
        let bytes = [0x0a, 2, b'h', b'i', 0x98, 0x02, 1];
        assert_eq!(top_level_fields(&bytes), vec![1, 35]);
    }

    #[test]
    fn bookkeeping_messages_are_skipped() {
        use waproto::protobuf::MessageField;
        let mut vote = wa::Message::default();
        vote.poll_update_message = MessageField::some(Default::default());
        assert!(matches!(classify(&vote), Content::Skip));
        let mut pin = wa::Message::default();
        pin.pin_in_chat_message = MessageField::some(Default::default());
        assert!(matches!(classify(&pin), Content::Skip));
    }

    #[test]
    fn round_videos_and_events_are_shown() {
        use waproto::protobuf::MessageField;
        let mut ptv = wa::Message::default();
        ptv.ptv_message = MessageField::some(Default::default());
        assert!(matches!(classify(&ptv), Content::Show(Kind::Video, None)));
        let mut event = wa::Message::default();
        let mut e = wa::message::EventMessage::default();
        e.name = Some("Dinner".into());
        event.event_message = MessageField::some(e);
        assert!(matches!(classify(&event), Content::Show(Kind::Event, Some(n)) if n == "Dinner"));
    }

    #[test]
    fn message_ids_look_like_whatsapp_ones() {
        let id = new_message_id();
        assert_eq!(id.len(), 22);
        assert!(id.starts_with("3EB0"));
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(id, new_message_id());
    }

    #[test]
    fn invite_codes_come_out_of_links() {
        assert_eq!(
            invite_code("https://chat.whatsapp.com/AbC123xyz"),
            Some("AbC123xyz")
        );
        assert_eq!(invite_code(" chat.whatsapp.com/AbC123/ "), Some("AbC123"));
        assert_eq!(invite_code("AbC123?utm=x"), Some("AbC123"));
        assert_eq!(invite_code("https://example.com/a b"), None);
        assert_eq!(invite_code(""), None);
    }

    #[test]
    fn votes_map_back_to_options() {
        use whatsapp_rust::wacore::poll::compute_option_hash;
        let options = ["Pizza".to_owned(), "Sushi".to_owned(), "Tacos".to_owned()];
        let hashes = vec![
            compute_option_hash("Tacos").to_vec(),
            compute_option_hash("Pizza").to_vec(),
        ];
        assert_eq!(chosen(&options, &hashes), [0, 2]);
        assert!(chosen(&options, &[]).is_empty());

        let mut key = wa::MessageKey::default();
        key.id = Some("POLL".into());
        let mut enc = wa::message::PollEncValue::default();
        enc.enc_payload = Some(vec![1, 2]);
        enc.enc_iv = Some(vec![3]);
        let mut update = wa::message::PollUpdateMessage::default();
        update.poll_creation_message_key = waproto::protobuf::MessageField::some(key);
        update.vote = waproto::protobuf::MessageField::some(enc);
        let mut m = wa::Message::default();
        m.poll_update_message = waproto::protobuf::MessageField::some(update);
        assert!(matches!(classify(&m), Content::Vote { poll_id, .. } if poll_id == "POLL"));
    }

    #[test]
    fn pins_are_recognised_with_their_duration() {
        use wa::message::pin_in_chat_message::Type;
        let pin = |kind: Type, secs: Option<u32>| {
            let mut key = wa::MessageKey::default();
            key.id = Some("ABC".into());
            let mut p = wa::message::PinInChatMessage::default();
            p.key = waproto::protobuf::MessageField::some(key);
            p.r#type = Some(kind);
            p.sender_timestamp_ms = Some(5000);
            let mut m = wa::Message::default();
            m.pin_in_chat_message = waproto::protobuf::MessageField::some(p);
            if let Some(secs) = secs {
                let mut info = wa::MessageContextInfo::default();
                info.message_add_on_duration_in_secs = Some(secs);
                m.message_context_info = waproto::protobuf::MessageField::some(info);
            }
            classify(&m)
        };
        assert!(matches!(
            pin(Type::PinForAll, Some(86_400)),
            Content::Pin { id, secs: Some(86_400), ts_ms: 5000 } if id == "ABC"
        ));
        assert!(matches!(
            pin(Type::PinForAll, None),
            Content::Pin {
                secs: Some(DEFAULT_PIN_SECS),
                ..
            }
        ));
        assert!(matches!(
            pin(Type::UnpinForAll, None),
            Content::Pin { secs: None, .. }
        ));
        assert!(matches!(
            pin_duration(86_400),
            whatsapp_rust::PinDuration::Hours24
        ));
        assert!(matches!(
            pin_duration(2_592_000),
            whatsapp_rust::PinDuration::Days30
        ));
    }

    #[test]
    fn reactions_are_recognised() {
        let mut key = wa::MessageKey::default();
        key.id = Some("ABC".into());
        let mut reaction = wa::message::ReactionMessage::default();
        reaction.key = waproto::protobuf::MessageField::some(key);
        reaction.text = Some("👍".into());
        reaction.sender_timestamp_ms = Some(1234);
        let mut m = wa::Message::default();
        m.reaction_message = waproto::protobuf::MessageField::some(reaction);
        match classify(&m) {
            Content::React { id, emoji, ts_ms } => {
                assert_eq!((id.as_str(), emoji.as_str(), ts_ms), ("ABC", "👍", 1234));
            }
            _ => panic!("not a reaction"),
        }
    }

    #[test]
    fn view_once_inside_a_device_wrapper_or_quote_is_never_kept() {
        use waproto::protobuf::MessageField;
        let mut image = wa::message::ImageMessage::default();
        image.caption = Some("private".into());
        let mut inner = wa::Message::default();
        inner.image_message = MessageField::some(image);
        let mut wrapper = wa::message::FutureProofMessage::default();
        wrapper.message = MessageField::some(inner);
        let mut once = wa::Message::default();
        once.view_once_message_v2 = MessageField::some(wrapper);
        let mut device = wa::message::DeviceSentMessage::default();
        let album_item = wacore::proto_helpers::wrap_as_album_child(once, Default::default());
        device.message = MessageField::some(album_item);
        let mut outer = wa::Message::default();
        outer.device_sent_message = MessageField::some(device);
        assert!(matches!(
            classify(&outer),
            Content::Show(Kind::ViewOnce, None)
        ));
        assert!(stored_bytes(&outer).is_none());

        let mut context = wa::ContextInfo::default();
        context.quoted_message = MessageField::some(outer);
        let reply = wa::Message::text_with_context("reply", context);
        assert!(stored_bytes(&reply).is_none());
        assert!(stored_bytes(&wa::Message::text("ordinary")).is_some());
    }

    #[test]
    fn replies_carry_their_quote() {
        use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
        let original = wa::Message::text("the original");
        let mut context = wa::ContextInfo::default();
        context.stanza_id = Some("ABC".into());
        context.participant = Some("111:3@s.whatsapp.net".into());
        context.quoted_message = waproto::protobuf::MessageField::from_box(Box::new(original));
        let reply = wa::Message::text_with_context("a reply", context);
        let q = quote_of(&reply).unwrap();
        assert_eq!(q.msg_id, "ABC");
        assert_eq!(q.sender.as_deref(), Some("111@s.whatsapp.net"));
        assert_eq!(q.preview, "the original");
        assert_eq!(q.chat, None);
        assert!(quote_of(&wa::Message::text("not a reply")).is_none());

        // Answered privately: it says which group the original is in.
        let mut context = wa::ContextInfo::default();
        context.stanza_id = Some("ABC".into());
        context.participant = Some("111@s.whatsapp.net".into());
        context.remote_jid = Some("123-456@g.us".into());
        let reply = wa::Message::text_with_context("a reply", context);
        assert_eq!(
            quote_of(&reply).unwrap().chat.as_deref(),
            Some("123-456@g.us")
        );
    }

    #[test]
    fn empty_message_is_skipped() {
        assert!(matches!(classify(&wa::Message::default()), Content::Skip));
    }

    #[test]
    fn admin_revoke_targets_the_original_author() {
        let by_admin = Target {
            id: "X".into(),
            by_sender: false,
            participant: Some("a@s.whatsapp.net".into()),
        };
        assert_eq!(
            by_admin.author(ME, true),
            ("a@s.whatsapp.net".into(), false)
        );
        // Deleting your own group message: the key names you, not "me".
        let own = Target {
            id: "X".into(),
            by_sender: true,
            participant: Some("me-jid@s.whatsapp.net".into()),
        };
        assert_eq!(own.author(ME, true), (ME.into(), true));
        let peer = Target {
            id: "X".into(),
            by_sender: true,
            participant: None,
        };
        assert_eq!(
            peer.author("b@s.whatsapp.net", false),
            ("b@s.whatsapp.net".into(), false)
        );
    }
}
