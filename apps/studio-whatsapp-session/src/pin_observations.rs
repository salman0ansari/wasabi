//! Passive current-session observations of ordinary own-DM pin add-ons.
//! Decrypted and admitted is not the same as a server-confirmed pin list.
use std::{
    collections::BTreeMap,
    sync::{Arc, Weak},
    time::{SystemTime, UNIX_EPOCH},
};

use tokio::sync::watch;
use whatsapp_rust::{
    prelude::{
        Client, Event, EventHandler, EventInterest, EventKind, InboundMessage, ProtoMessage, wa,
    },
    types::{events::BatchOrigin, message::EditAttribute},
};

use crate::{
    group_details::connected,
    relations::{local, message_id},
    text::{Routes, direct, length_delimited},
    wire::{PIN_OBSERVATIONS, PinObservation, PinObservedAction, Scope},
};

#[derive(Clone, Copy)]
pub(crate) struct Ready {
    account: Scope,
    after_ms: i64,
}

impl Ready {
    pub(crate) fn current(account: Scope) -> Option<Self> {
        Some(Self {
            account,
            after_ms: wall_ms()?,
        })
    }
}

fn wall_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
    .filter(|n| *n > 0)
}

type ItemKey = (Scope, Scope);

#[derive(Clone, Copy)]
struct Entry {
    authored: i64,
    action: Option<PinObservedAction>,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    account: Option<Scope>,
    rows: BTreeMap<ItemKey, Entry>,
    full: bool,
}

impl Snapshot {
    fn observe(&mut self, ready: Ready, row: PinObservation, authored: i64) -> bool {
        if self.account.is_some_and(|scope| scope != ready.account) {
            self.rows.clear();
            self.full = true;
            return true;
        }
        if self.full {
            return false;
        }
        self.account = Some(ready.account);
        let key = (row.peer, row.key);
        if let Some(old) = self.rows.get_mut(&key) {
            if old.authored < authored {
                *old = Entry {
                    authored,
                    action: Some(row.action),
                };
                return true;
            }
            // Conflicting variants at the same authored instant do not
            // establish an order. Preserve a tombstone for this instant.
            return old.authored == authored
                && old.action.is_some_and(|seen| seen != row.action)
                && old.action.take().is_some();
        }
        if self.rows.len() == PIN_OBSERVATIONS {
            self.rows.clear();
            self.full = true;
        } else {
            self.rows.insert(
                key,
                Entry {
                    authored,
                    action: Some(row.action),
                },
            );
        }
        true
    }

    pub(crate) fn for_account(&self, scope: Scope, routes: &Routes) -> Vec<PinObservation> {
        if self.account != Some(scope) || self.full {
            return Vec::new();
        }
        self.rows
            .iter()
            .filter_map(|(&(peer, key), row)| {
                routes
                    .own_forward
                    .permits(scope, (peer, key))
                    .then_some(())?;
                Some(PinObservation {
                    peer,
                    key,
                    action: row.action?,
                })
            })
            .collect()
    }
}

pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) ready: watch::Receiver<Option<Ready>>,
    pub(crate) latest: watch::Sender<Snapshot>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::Messages])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::Messages(batch) = &*event else {
            return;
        };
        // In the pin, PDO and newsletter projections bypass the durability
        // hook. A positive flag here is admission, not a Wasabi pin write.
        if !batch.hook_committed || batch.origin != BatchOrigin::Live {
            return;
        }
        let (Some(ready), Some(client), Some(now)) =
            (*self.ready.borrow(), self.client.upgrade(), wall_ms())
        else {
            return;
        };
        if !connected(&client, &self.routes, ready.account) {
            return;
        }
        for message in &*batch.messages {
            if let Some((row, authored)) = candidate(&client, &self.routes, ready, now, message) {
                self.latest
                    .send_if_modified(|book| book.observe(ready, row, authored));
            }
        }
    }
}

fn candidate(
    client: &Client,
    routes: &Routes,
    ready: Ready,
    now: i64,
    incoming: &InboundMessage,
) -> Option<(PinObservation, i64)> {
    use wa::message::pin_in_chat_message::Type::{PinForAll, UnpinForAll};

    let info = &incoming.info;
    let src = &info.source;
    if !src.is_self_fanout()
        || src.is_group
        || src.broadcast_list_owner.is_some()
        || info.is_status_stanza
        || info.is_offline
        || info.unavailable_request_id.is_some()
        || info.bot_info.is_some()
        || info
            .meta_info
            .as_ref()
            .is_some_and(|m| m.scheduled.is_some())
        || info.edit != EditAttribute::PinInChat
        || incoming.edit_origin.is_some()
        || incoming.comment_target.is_some()
        || incoming.ephemeral_expiration.is_some_and(|n| n > 0)
        || !message_id(info.id.as_str())
    {
        return None;
    }
    let actor = direct(&src.sender)?;
    let chat = direct(&src.chat).filter(|chat| chat == &src.chat)?;
    if !local(client, &actor) || local(client, &chat) || src.recipient.as_ref() != Some(&chat) {
        return None;
    }
    let chat_index = chat.to_string();
    if info
        .device_sent_meta
        .as_ref()
        .is_some_and(|meta| meta.destination_jid != chat_index)
    {
        return None;
    }

    let pin = incoming.message.pin_in_chat_message.as_option()?;
    let context = incoming.message.message_context_info.as_option()?;
    let pin_len = pin.encoded_len();
    let context_len = context.encoded_len();
    if pin_len > 512
        || context_len > 1024
        || incoming.message.encoded_len()
            != length_delimited(63, pin_len) + length_delimited(35, context_len)
        || context.message_add_on_expiry_type.is_some()
    {
        return None;
    }
    let action = match (pin.r#type?, context.message_add_on_duration_in_secs?) {
        (PinForAll, 86_400) => PinObservedAction::Hours24,
        (PinForAll, 604_800) => PinObservedAction::Days7,
        (PinForAll, 2_592_000) => PinObservedAction::Days30,
        (UnpinForAll, 0) => PinObservedAction::Unpinned,
        _ => return None,
    };
    let key = pin.key.as_option()?;
    if key.from_me != Some(true)
        || key.participant.is_some()
        || key.remote_jid.as_deref() != Some(chat_index.as_str())
    {
        return None;
    }
    let id = key
        .id
        .as_deref()
        .filter(|id| *id != info.id.as_str() && message_id(id))?;
    let authored = pin.sender_timestamp_ms?;
    let envelope = info.timestamp.as_millis();
    if authored < ready.after_ms
        || authored > now
        || envelope <= 0
        || authored.abs_diff(envelope) > 120_000
        || authored.abs_diff(now) > 120_000
    {
        return None;
    }
    let peer = routes.peer(&ready.account, &chat_index);
    let key = routes.receipt_key(&ready.account, &peer, id);
    routes
        .own_forward
        .permits(ready.account, (peer, key))
        .then_some((PinObservation { peer, key, action }, authored))
}
