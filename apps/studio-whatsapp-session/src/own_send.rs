//! An explicit, one-handoff edit or sender revoke of a locally bound DM.
//! The SDK response is not authenticated lifecycle observation.
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::{
    EditRequest, MessageRef,
    prelude::{Client, MessageBuilderExt, wa},
};

use crate::{
    relations::local,
    text::Routes,
    wire::{MutationAction, OwnCommand, Scope, SendOutcome},
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    command: OwnCommand,
) -> SendOutcome {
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
    let Some(id) = routes.open_own_id(&account, &command.peer, &command.key, command.capsule)
    else {
        return SendOutcome::NotStarted;
    };
    let Ok(target) = MessageRef::new(&chat, id, None, true) else {
        return SendOutcome::NotStarted;
    };
    let Some(now) = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|time| i64::try_from(time.as_millis()).ok())
    else {
        return SendOutcome::NotStarted;
    };
    let limit = match &command.action {
        MutationAction::Edit(_) => 15 * 60 * 1000,
        MutationAction::Revoke => 48 * 60 * 60 * 1000,
    };
    let age = now.saturating_sub(command.created_ms);
    if command.created_ms <= 0 || !(0..limit).contains(&age) {
        return SendOutcome::NotStarted;
    }
    let budget = Duration::from_millis((limit - age).min(35_000) as u64);
    let action = async {
        match command.action {
            MutationAction::Edit(body) => {
                client
                    .edit_message(EditRequest::new(target, wa::Message::text(body)))
                    .await
            }
            MutationAction::Revoke => client.revoke_message(&target).await,
        }
    };
    match tokio::time::timeout(budget, action).await {
        Ok(Ok(result)) if result.to == chat => SendOutcome::HandedToConnection,
        // No second operation is prepared after a missing SDK outcome.
        _ => SendOutcome::Unknown,
    }
}
