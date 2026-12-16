//! Direct, previously received message only. The typed SDK builder targets
//! the recovered exact ID; normal transport device/session resolution stays
//! within that one SDK call. No app target lookup, retries, or delivery claim.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{MessageRef, prelude::Client};

use crate::{
    relations::local,
    text::Routes,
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
) -> SendOutcome {
    let Some(emoji) = emoji(command.glyph) else {
        return SendOutcome::NotStarted;
    };
    let Some(chat) = routes.open_chat_route(&account, &command.peer, false, command.route) else {
        return SendOutcome::NotStarted;
    };
    if !client.is_logged_in()
        || !client.is_socket_connected()
        || routes.account_scope(&client) != Some(account)
        || local(&client, &chat)
    {
        return SendOutcome::NotStarted;
    }
    let Some(id) =
        routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
    else {
        return SendOutcome::NotStarted;
    };
    // Never send the saved body or the capsule; only use the protected
    // original addressing inside the standard MessageRef.
    drop(command.proof);
    let Ok(target) = MessageRef::new(&chat, id, Some(&chat), false) else {
        return SendOutcome::NotStarted;
    };
    let chat_index = chat.to_string();
    match tokio::time::timeout(
        Duration::from_secs(45),
        client.send_reaction(&target, emoji),
    )
    .await
    {
        Ok(Ok(result))
            if result.to == chat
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
                                    && key.participant.is_none()
                            })
                    }) =>
        {
            SendOutcome::HandedToConnection
        }
        // A transport/SDK error after calling the verb is not proof that
        // the reaction wasn't sent, and must not initiate a resend.
        _ => SendOutcome::Unknown,
    }
}
