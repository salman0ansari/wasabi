//! A previously received direct or ordinary group text. The standard SDK
//! builder gets only the exact stored author/message key, never its body.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{MessageRef, prelude::Client};

use crate::{
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, group_may_send},
    wire::{ReactCommand, Scope, SendOutcome},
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

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    mut command: ReactCommand,
    store: Option<Arc<WorkerStore>>,
) -> SendOutcome {
    let Some(emoji) = emoji(command.glyph) else {
        return SendOutcome::NotStarted;
    };
    let group = command.group.is_some();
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
    let (id, author, fence) = if let Some(group) = &command.group {
        let Some((id, author)) = routes.open_group_message_ref(
            &account,
            &command.peer,
            &chat,
            &group.actor,
            &mut command.proof,
        ) else {
            return SendOutcome::NotStarted;
        };
        let Some(store) = store.as_ref() else {
            return SendOutcome::NotStarted;
        };
        let intent = routes.digest(
            b"one-group-reaction-in-flight/v1",
            &[&account, &command.peer, &command.proof.identity],
        );
        match store.group_reaction_pending(intent) {
            Ok(true) => return SendOutcome::Unknown,
            Ok(false) => (),
            Err(_) => return SendOutcome::NotStarted,
        }
        if local(&client, &author)
            || !group_may_send(
                &client,
                &chat,
                group.destination.observed_subject.as_deref(),
                Some(&author),
            )
            .await
            || !live()
        {
            return SendOutcome::NotStarted;
        }
        let Ok(fence) = store.reserve_group_reaction(account, intent, command.glyph) else {
            return SendOutcome::NotStarted;
        };
        (id, author, Some(fence))
    } else {
        let Some(id) =
            routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
        else {
            return SendOutcome::NotStarted;
        };
        (id, chat.clone(), None)
    };
    drop(command.proof);
    let (Ok(target), true) = (MessageRef::new(&chat, id, Some(&author), false), live()) else {
        // No call was admitted; the privately held reservation can be released.
        if let Some(fence) = fence {
            let _ = fence.release();
        }
        return SendOutcome::NotStarted;
    };
    let chat_index = chat.to_string();
    let expected_author = group.then(|| author.to_string());
    let result = tokio::time::timeout(
        Duration::from_secs(45),
        client.send_reaction(&target, emoji),
    )
    .await;
    let Ok(Ok(result)) = result else {
        return SendOutcome::Unknown;
    };
    let exact = result.to == chat
        && result
            .message
            .reaction_message
            .as_option()
            .is_some_and(|reaction| {
                reaction.text.as_deref() == Some(emoji)
                    && reaction.key.as_option().is_some_and(|key| {
                        key.remote_jid.as_deref() == Some(chat_index.as_str())
                            && key.id.as_deref() == Some(target.id().as_str())
                            && key.from_me == Some(false)
                            && key.participant.as_deref() == expected_author.as_deref()
                    })
            });
    if !exact || (group && !live()) {
        return SendOutcome::Unknown;
    }
    // Only the same typed handoff releases a group reaction intent for a
    // later deliberate action. A cleanup failure can keep the hold, but
    // doesn't turn the known typed handoff into an uncertain provider result.
    if let Some(guard) = fence {
        let _ = guard.release();
    }
    // No peer delivery or optimistic badge.
    SendOutcome::HandedToConnection
}
