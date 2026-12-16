//! Passive, session-only fact from the exact 1:1 timer control. This is not
//! the account/contact default notification or disappearing message content.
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
    types::{
        events::BatchOrigin,
        message::{EditAttribute, MessageCategory},
    },
};

use crate::{
    group_details::connected,
    relations::{local, message_id},
    text::{Routes, direct, length_delimited},
    wire::{DirectTimer, DirectTimerMode, MAX_DIRECT_TIMERS, Scope},
};

const FRESH_MS: i64 = 120_000;
const FUTURE_ENVELOPE_MS: i64 = 5_000;

fn wall_ms() -> Option<i64> {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ready {
    account: Scope,
    after_ms: i64,
}

impl Ready {
    pub(crate) fn current(account: Scope) -> Option<Self> {
        let after_ms = wall_ms()?;
        (account != [0; 32] && after_ms > 0).then_some(Self { account, after_ms })
    }
}

#[derive(Clone, Copy)]
struct Change {
    peer: Scope,
    version_ms: i64,
    mode: Option<DirectTimerMode>,
}

#[derive(Default)]
pub(crate) struct Snapshot {
    ready: Option<Ready>,
    latest: BTreeMap<Scope, Change>,
    withheld: bool,
}

impl Snapshot {
    fn begin(&mut self, ready: Ready) {
        if self.ready != Some(ready) {
            *self = Self {
                ready: Some(ready),
                ..Self::default()
            };
        }
    }

    fn record(&mut self, change: Change) {
        if self.withheld {
            return;
        }
        if let Some(old) = self.latest.get_mut(&change.peer) {
            if change.version_ms > old.version_ms {
                *old = change;
            } else if change.version_ms == old.version_ms && change.mode != old.mode {
                // Equal contradictory observations cannot resurrect a value.
                old.mode = None;
            }
        } else if self.latest.len() == MAX_DIRECT_TIMERS {
            // Do not recycle a route's ordering fence under pressure.
            self.latest.clear();
            self.withheld = true;
        } else {
            self.latest.insert(change.peer, change);
        }
    }

    pub(crate) fn for_account(&self, account: Scope) -> Vec<DirectTimer> {
        if self.withheld || self.ready.is_none_or(|ready| ready.account != account) {
            return Vec::new();
        }
        self.latest
            .values()
            .filter_map(|change| {
                change.mode.map(|mode| DirectTimer {
                    peer: change.peer,
                    mode,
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
        if !batch.hook_committed || batch.origin != BatchOrigin::Live || batch.messages.len() != 1 {
            return;
        }
        let (Some(client), Some(ready)) = (self.client.upgrade(), *self.ready.borrow()) else {
            return;
        };
        if !connected(&client, &self.routes, ready.account) {
            return;
        }
        let Some(change) = project(&client, &self.routes, ready, &batch.messages[0]) else {
            return;
        };
        if *self.ready.borrow() == Some(ready) && connected(&client, &self.routes, ready.account) {
            self.latest.send_modify(|snapshot| {
                snapshot.begin(ready);
                snapshot.record(change);
            });
        }
    }
}

fn project(
    client: &Client,
    routes: &Routes,
    ready: Ready,
    item: &InboundMessage,
) -> Option<Change> {
    use wa::message::protocol_message::Type::EphemeralSetting;
    let msg = &item.message;
    let protocol = msg.protocol_message.as_option()?;
    if protocol.r#type != Some(EphemeralSetting) {
        return None;
    }
    let info = &item.info;
    let src = &info.source;
    let chat = direct(&src.chat)?;
    if src.is_group
        || src.is_from_me
        || src.broadcast_list_owner.is_some()
        || direct(&src.sender).as_ref() != Some(&chat)
        || local(client, &chat)
        || src
            .sender_alt
            .as_ref()
            .is_some_and(|id| direct(id).is_none_or(|id| local(client, &id)))
        || src.recipient.is_some()
        || src.recipient_alt.is_some()
        || info.is_status_stanza
        || info.is_offline
        || info.bot_info.is_some()
        || info.device_sent_meta.is_some()
        || info.unavailable_request_id.is_some()
        || info.peer_recipient_pn.is_some()
        || !matches!(info.category, MessageCategory::Empty)
        || !matches!(info.edit, EditAttribute::Empty)
        || item.edit_origin.is_some()
        || item.comment_target.is_some()
        || item.ephemeral_expiration.is_some()
        || !message_id(info.id.as_str())
        || info.meta_info.as_ref().is_some_and(|meta| {
            meta.is_group_status
                || meta.scheduled.is_some()
                || meta.session_scope.is_some()
                || meta.thread_message_id.is_some()
                || meta.target_id.is_some()
                || meta.target_chat.is_some()
                || meta.target_sender.is_some()
        })
    {
        return None;
    }

    let seconds = protocol.ephemeral_expiration?;
    let at = protocol.ephemeral_setting_timestamp?;
    let mut mode = wa::DisappearingMode::default();
    mode.initiator = Some(wa::disappearing_mode::Initiator::ChangedInChat);
    mode.trigger = Some(wa::disappearing_mode::Trigger::Unknown);
    let mut expected = wa::message::ProtocolMessage::default();
    expected.r#type = Some(EphemeralSetting);
    expected.ephemeral_expiration = Some(seconds);
    expected.ephemeral_setting_timestamp = Some(at);
    expected.disappearing_mode = waproto::protobuf::MessageField::some(mode);
    if protocol != &expected || protocol.encoded_len() != expected.encoded_len() {
        return None; // Not the pin's exact changed-in-this-chat control.
    }
    let context = match msg.message_context_info.as_option() {
        Some(context) => length_delimited(35, crate::polls::ordinary_context(context)?),
        None => 0,
    };
    if msg.encoded_len() != length_delimited(12, protocol.encoded_len()) + context {
        return None; // No mixed, wrapped, protected, or ordinary body.
    }

    let now = wall_ms()?;
    let version_ms = at.checked_mul(1000)?;
    let envelope_ms = info.timestamp.as_millis();
    if version_ms <= ready.after_ms
        || envelope_ms <= ready.after_ms
        || version_ms > now.saturating_add(FUTURE_ENVELOPE_MS)
        || envelope_ms > now.saturating_add(FUTURE_ENVELOPE_MS)
        || now.saturating_sub(envelope_ms) > FRESH_MS
        || version_ms.abs_diff(envelope_ms) > FRESH_MS as u64
    {
        return None;
    }
    Some(Change {
        peer: routes.peer(&ready.account, &chat.to_string()),
        version_ms,
        mode: match seconds {
            0 => Some(DirectTimerMode::Off),
            86_400 => Some(DirectTimerMode::Day),
            604_800 => Some(DirectTimerMode::Week),
            7_776_000 => Some(DirectTimerMode::NinetyDays),
            // An exactly scoped newer unsupported setting withholds the
            // old caption; never treat absent or unknown duration as Off.
            _ => None,
        },
    })
}
