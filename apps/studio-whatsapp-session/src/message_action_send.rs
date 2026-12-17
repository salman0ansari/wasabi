//! An explicit add-on scoped to one exact linked message. The worker opens
//! its protected key and never sends a copy of the original message body.
use std::{sync::Arc, time::Duration};

use tokio::sync::watch;
use whatsapp_rust::{
    MessageRef, PinDuration,
    prelude::{Client, wa},
};

use crate::{
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::local,
    text::{Routes, group_may_send},
    wire::{
        MessageAction, MessageActionCommand, MessageActionProof, PinAction, Scope, SendOutcome,
    },
};

fn emoji(glyph: u8) -> Option<&'static str> {
    match glyph {
        0 => Some(""), // Pinned typed reaction verb documents removal.
        1 => Some("👍"),
        2 => Some("❤️"),
        3 => Some("😂"),
        4 => Some("😮"),
        5 => Some("😢"),
        6 => Some("🙏"),
        7 => Some("🔥"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
enum Plan {
    React(&'static str),
    Pin(Option<PinDuration>, u32),
}

impl Plan {
    fn new(action: MessageAction) -> Option<Self> {
        Some(match action {
            MessageAction::Reaction(glyph) => Self::React(emoji(glyph)?),
            MessageAction::Pin(PinAction::Hours24) => Self::Pin(Some(PinDuration::Hours24), 86_400),
            MessageAction::Pin(PinAction::Days7) => Self::Pin(Some(PinDuration::Days7), 604_800),
            MessageAction::Pin(PinAction::Days30) => {
                Self::Pin(Some(PinDuration::Days30), 2_592_000)
            }
            MessageAction::Pin(PinAction::Unpin) => Self::Pin(None, 0),
        })
    }

    fn exact(self, message: &wa::Message, check_key: impl Fn(&wa::MessageKey) -> bool) -> bool {
        match self {
            Self::React(glyph) => message
                .reaction_message
                .as_option()
                .is_some_and(|reaction| {
                    reaction.text.as_deref() == Some(glyph)
                        && reaction.key.as_option().is_some_and(check_key)
                }),
            Self::Pin(duration, seconds) => {
                use wa::message::pin_in_chat_message::Type;
                let expected = if duration.is_some() {
                    Type::PinForAll
                } else {
                    Type::UnpinForAll
                };
                message.pin_in_chat_message.as_option().is_some_and(|pin| {
                    pin.r#type == Some(expected) && pin.key.as_option().is_some_and(check_key)
                }) && message
                    .message_context_info
                    .as_option()
                    .and_then(|context| context.message_add_on_duration_in_secs)
                    == Some(seconds)
            }
        }
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    command: MessageActionCommand,
    store: Option<Arc<WorkerStore>>,
    removal_gap: watch::Receiver<bool>,
) -> SendOutcome {
    let Some(plan) = Plan::new(command.action) else {
        return SendOutcome::NotStarted;
    };
    let group = command.group.is_some();
    let mut proof = match command.proof {
        MessageActionProof::Received(proof) => proof,
        MessageActionProof::OwnDirectPin { key, capsule } => {
            if group || command.direct_removal.is_some() {
                return SendOutcome::NotStarted;
            }
            let Some(store) = store.as_deref() else {
                return SendOutcome::NotStarted;
            };
            return OwnPin {
                client: &client,
                routes: &routes,
                account,
                store,
                removal_gap: &removal_gap,
            }
            .submit(
                command.peer,
                command.route,
                key,
                capsule,
                command.action,
                plan,
            )
            .await;
        }
    };
    let removal = command.direct_removal;
    match (group, plan, removal) {
        (false, Plan::React(""), Some(reviewed))
            if reviewed.valid() && reviewed.actor == routes.own_direct_reactor(&account) => {}
        (false, Plan::React(""), _) | (_, _, Some(_)) => return SendOutcome::NotStarted,
        _ => {}
    }
    let Some(chat) = routes.open_chat_route(&account, &command.peer, group, command.route) else {
        return SendOutcome::NotStarted;
    };
    let live = || {
        client.is_logged_in()
            && client.is_socket_connected()
            && routes.account_scope(&client) == Some(account)
    };
    if !live() || local(&client, &chat) {
        return SendOutcome::NotStarted;
    }
    let (id, author) = if let Some(group) = &command.group {
        let Some(proven) =
            routes.open_group_message_ref(&account, &command.peer, &chat, &group.actor, &mut proof)
        else {
            return SendOutcome::NotStarted;
        };
        proven
    } else {
        let Some(id) = routes.open_direct_message_id(&account, &command.peer, &chat, &mut proof)
        else {
            return SendOutcome::NotStarted;
        };
        (id, chat.clone())
    };
    if local(&client, &author) {
        return SendOutcome::NotStarted;
    }
    let fence_policy: Option<(MessageFenceKind, &[u8])> = match (plan, group) {
        (Plan::React(""), false) => Some((
            MessageFenceKind::OwnDirectReactionRemoval,
            b"own-direct-reaction-removal-generation/v1",
        )),
        (Plan::React(_), true) => Some((
            MessageFenceKind::GroupReaction,
            b"one-group-reaction-in-flight/v1",
        )),
        (Plan::Pin(..), _) => Some((
            MessageFenceKind::MessagePin,
            b"one-chat-message-pin-in-flight/v1",
        )),
        (Plan::React(_), false) => None,
    };
    let pending = if let Some((kind, domain)) = fence_policy {
        let Some(store) = store.as_ref() else {
            return SendOutcome::NotStarted;
        };
        let intent = match removal {
            Some(reviewed) => routes.digest(
                domain,
                &[
                    &account,
                    &command.peer,
                    &proof.identity,
                    &reviewed.authored_ms.to_be_bytes(),
                ],
            ),
            None => routes.digest(domain, &[&account, &command.peer, &proof.identity]),
        };
        match store.message_action_pending(kind, intent) {
            Ok(true) => return SendOutcome::Unknown,
            Ok(false) => (),
            Err(_) => return SendOutcome::NotStarted,
        }
        Some((store, kind, intent))
    } else {
        None
    };
    drop(proof);
    if let Some(group) = &command.group
        && (!group_may_send(
            &client,
            &chat,
            group.destination.observed_subject.as_deref(),
            Some(&author),
        )
        .await
            || !live())
    {
        return SendOutcome::NotStarted;
    }
    let Ok(target) = MessageRef::new(&chat, id, Some(&author), false) else {
        return SendOutcome::NotStarted;
    };
    let fence = if let Some((store, kind, intent)) = pending {
        let Ok(fence) = store.reserve_message_action(kind, account, intent, command.action.tag())
        else {
            return SendOutcome::NotStarted;
        };
        Some(fence)
    } else {
        None
    };
    if !live() {
        if let Some(fence) = fence {
            let _ = fence.release();
        }
        return SendOutcome::NotStarted;
    }
    let result = tokio::time::timeout(Duration::from_secs(45), async {
        match plan {
            Plan::React(glyph) => client.send_reaction(&target, glyph).await,
            Plan::Pin(Some(duration), _) => client.pin_message(&target, duration).await,
            Plan::Pin(None, _) => client.unpin_message(&target).await,
        }
    })
    .await;
    let Ok(Ok(result)) = result else {
        return SendOutcome::Unknown;
    };
    let chat_index = chat.to_string();
    let expected_author = group.then(|| author.to_string());
    if result.to != chat
        || (fence_policy.is_some() && !live())
        || !plan.exact(&result.message, |key| {
            key.remote_jid.as_deref() == Some(chat_index.as_str())
                && key.id.as_deref() == Some(target.id().as_str())
                && key.from_me == Some(false)
                && key.participant.as_deref() == expected_author.as_deref()
        })
    {
        return SendOutcome::Unknown;
    }
    // An own-DM removal cannot be reissued against this observed authored
    // generation, even after a successful handoff. A handoff isn't an echo.
    // The other actions retain their existing exact-success release policy.
    if let Some(guard) = fence
        && removal.is_none()
    {
        let _ = guard.release();
    }
    SendOutcome::HandedToConnection
}

// The original was sent by this Wasabi account in an ordinary direct chat.
// No group routing, address fallback, fresh metadata read, or reaction verb.
struct OwnPin<'a> {
    client: &'a Client,
    routes: &'a Routes,
    account: Scope,
    store: &'a WorkerStore,
    removal_gap: &'a watch::Receiver<bool>,
}

impl OwnPin<'_> {
    async fn submit(
        &self,
        peer: Scope,
        route: Vec<u8>,
        key: Scope,
        capsule: Vec<u8>,
        action: MessageAction,
        plan: Plan,
    ) -> SendOutcome {
        let Plan::Pin(duration, _) = plan else {
            return SendOutcome::NotStarted;
        };
        let Self {
            client,
            routes,
            account,
            store,
            removal_gap,
        } = *self;
        let live = || {
            !*removal_gap.borrow()
                && client.is_logged_in()
                && client.is_socket_connected()
                && routes.account_scope(client) == Some(account)
                && routes.own_forward.permits(account, (peer, key))
                && store.verify_cwd().is_ok()
        };
        let Some(chat) = routes.open_chat_route(&account, &peer, false, route) else {
            return SendOutcome::NotStarted;
        };
        if local(client, &chat) || !live() {
            return SendOutcome::NotStarted;
        }
        let Some(id) = routes.open_own_id(&account, &peer, &key, false, capsule) else {
            return SendOutcome::NotStarted;
        };
        let Ok(target) = MessageRef::new(&chat, id, None, true) else {
            return SendOutcome::NotStarted;
        };
        let fence_kind = MessageFenceKind::MessagePin;
        let item = routes.digest(
            b"own-direct-message-pin-in-flight/v1",
            &[&account, &peer, &key],
        );
        match store.message_action_pending(fence_kind, item) {
            Ok(false) => (),
            Ok(true) => return SendOutcome::Unknown,
            Err(_) => return SendOutcome::NotStarted,
        }
        let Ok(fence) = store.reserve_message_action(fence_kind, account, item, action.tag())
        else {
            return SendOutcome::NotStarted;
        };
        if !live() {
            let _ = fence.release();
            return SendOutcome::NotStarted;
        }
        let result = tokio::time::timeout(Duration::from_secs(45), async {
            match duration {
                Some(duration) => client.pin_message(&target, duration).await,
                None => client.unpin_message(&target).await,
            }
        })
        .await;
        let Ok(Ok(result)) = result else {
            return SendOutcome::Unknown;
        };
        let chat_index = chat.to_string();
        if result.to != chat
            || !live()
            || !plan.exact(&result.message, |raw| {
                raw.remote_jid.as_deref() == Some(chat_index.as_str())
                    && raw.id.as_deref() == Some(target.id().as_str())
                    && raw.from_me == Some(true)
                    && raw.participant.is_none()
            })
        {
            return SendOutcome::Unknown;
        }
        // This is the exact SDK handoff, not an observed server pin list.
        let _ = fence.release();
        SendOutcome::HandedToConnection
    }
}
