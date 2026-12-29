//! The WhatsApp side: runs whatsapp-rust on its own Tokio runtime, turns its
//! events into store writes, and tells the UI what changed.
//!
//! This is the only module that sees whatsapp-rust types.

pub mod account;
mod acts;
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
mod held;
#[cfg(test)]
mod held_tests;
mod ingest;
mod interactive;
mod media;
mod network;
#[cfg(test)]
mod order_tests;
mod portrait;
mod protocol;
#[cfg(test)]
mod read_tests;
mod send;
mod status;
mod sticker;
mod twins;
mod upload;
mod vcard;

use acts::*;
use ingest::*;
use protocol::*;
use send::*;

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
    ForwardBody, ME, MessageTarget, NewMessage, Notice, OutQuote, Outgoing, PendingVote,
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
    let mut held = held::Held::default();
    loop {
        let (event_tx, mut events) = unbounded_channel();
        let ends = (event_tx, &mut events);
        let end = session(&paths, &mut commands, &ui, &mut cache_cap, &mut held, ends).await;
        // Nothing of one account may reach the next.
        if let Ok(End::LoggedOut) = end {
            held = held::Held::default();
        } else {
            held.keep(&mut events);
        }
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
    held: &mut held::Held,
    (event_tx, events): (
        UnboundedSender<Arc<Event>>,
        &mut UnboundedReceiver<Arc<Event>>,
    ),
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
        let turn: Result<Option<End>> = async {
        let now_available = files.available();
        if now_available != available {
            available = now_available;
            let _ = ui.unbounded_send(Update::OnceAvailable(available.clone()));
        }
        let expiring = expiry::sweep(&mut store, ui);
        media.start(&mut store, &client, online);
        files.pump(&mut store, online.then(|| client.clone()), cache_cap);
        let again = held.next();
        tokio::select! {
            () = tokio::time::sleep_until(again.unwrap_or(looked)), if again.is_some() => {
                if held.retry(&mut store, ui, &mut files) && online {
                    remember_own_ids(&client, &mut store)?;
                    flush_outbox(&mut store, &sender)?;
                }
            }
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
                let Some(event) = event else { return Ok(None) };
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
                match held.event(&event, &mut store, ui, &mut files) {
                    Ok(Some(End::LoggedOut)) => {
                        calls.clear();
                        return Ok(Some(End::LoggedOut));
                    }
                    Ok(_) => {}
                    Err(e) => {
                        log::error!("could not store a WhatsApp event: {e:#}");
                        if held::passes(&e) {
                            held.tell(ui);
                        }
                    }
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
                    Done::Edited(t, text) => {
                        let now = chrono::Utc::now().timestamp_millis();
                        w.edit(&t.chat_jid, ME, true, &t.msg_id, text, now)
                    },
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
                        return Ok(None);
                    }
                    let Ok(jid) = chat.parse() else {return Ok(None)};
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
                        return Ok(None);
                    }
                    // Shown at once; set back if WhatsApp doesn't take it.
                    store.write(|w| w.set_blocked(std::slice::from_ref(&jid), blocked))?;
                    let _ = ui.unbounded_send(Update::DataChanged);
                    let _ = in_order.send(Box::pin(contact::set_blocked(client.clone(), jid, blocked, done_tx.clone())));
                }
                Some(Command::SetTimer { chat, secs }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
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
                    return Ok(Some(End::LoggedOut));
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
                        return Ok(None);
                    }
                    let Some(target) = store.write(|w| w.message_target(row))? else {
                        return Ok(None);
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
                        return Ok(None);
                    };
                    if for_everyone {
                        // Others' messages only in groups, as an admin; the
                        // server checks that we are one.
                        if !t.from_me && !t.chat_jid.ends_with("@g.us") {
                            return Ok(None);
                        }
                        if !online {
                            let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                            return Ok(None);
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
                        return Ok(None);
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
                        return Ok(None);
                    };
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
                    }
                    tokio::spawn(send_pin(client.clone(), t, secs, done_tx.clone()));
                }
                Some(Command::ChatAction { chat, action }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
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
                        return Ok(None);
                    }
                    tokio::spawn(create_poll(client.clone(), chat, question, options, multiple, done_tx.clone()));
                }
                Some(Command::Vote { row, choices }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
                    }
                    if let Some((target, poll)) = store.write(|w| w.poll_source(row))? {
                        tokio::spawn(send_vote(client.clone(), target, poll, choices, done_tx.clone()));
                    }
                }
                Some(Command::Group { chat, act }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
                    }
                    tokio::spawn(group_act(client.clone(), chat, act, ui.clone(), done_tx.clone()));
                }
                Some(Command::CreateGroup { name }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
                    }
                    tokio::spawn(create_group(client.clone(), name, ui.clone(), done_tx.clone()));
                }
                Some(Command::JoinGroup { link }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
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
                        return Ok(None);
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
                        return Ok(None);
                    }
                    tokio::spawn(channels::follow(client.clone(), link, done_tx.clone()));
                }
                Some(Command::UnfollowChannel { chat }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
                    }
                    tokio::spawn(channels::unfollow(client.clone(), chat, done_tx.clone()));
                }
                Some(Command::DeleteStatus { id }) => {
                    if !online {
                        let _ = ui.unbounded_send(Update::Problem(OFFLINE.into()));
                        return Ok(None);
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
                    return Ok(Some(End::Quit));
                }
            },
            outcome = &mut running => {
                log::warn!("WhatsApp client stopped: {outcome:?}");
                calls.lost(&mut store)?;
                return Ok(Some(End::Stopped));
            }
        }
        Ok(None)
        }
        .await;
        match turn {
            Ok(None) => {}
            Ok(Some(End::Stopped)) => return Ok(End::Stopped),
            Ok(Some(end)) => {
                stop(running).await;
                return Ok(end);
            }
            // No reason to hang up on anyone.
            Err(e) if held::passes(&e) => {
                log::error!("could not save: {e:#}");
                held.tell(ui);
            }
            Err(e) => return Err(e),
        }
    }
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

#[cfg(test)]
mod tests;
