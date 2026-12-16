//! An explicit add-on scoped to one exact received direct or ordinary group
//! text. The SDK sees only its protected key, not a copy of the original body.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{
    MessageRef, PinDuration,
    prelude::{Client, wa},
};

use crate::{
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::local,
    text::{Routes, group_may_send},
    wire::{MessageAction, MessageActionCommand, PinAction, Scope, SendOutcome},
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
    mut command: MessageActionCommand,
    store: Option<Arc<WorkerStore>>,
) -> SendOutcome {
    let Some(plan) = Plan::new(command.action) else {
        return SendOutcome::NotStarted;
    };
    let group = command.group.is_some();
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
        let Some(proven) = routes.open_group_message_ref(
            &account,
            &command.peer,
            &chat,
            &group.actor,
            &mut command.proof,
        ) else {
            return SendOutcome::NotStarted;
        };
        proven
    } else {
        let Some(id) =
            routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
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
                    &command.proof.identity,
                    &reviewed.authored_ms.to_be_bytes(),
                ],
            ),
            None => routes.digest(domain, &[&account, &command.peer, &command.proof.identity]),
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
    drop(command.proof);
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
