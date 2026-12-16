//! A one-handoff edit or sender revoke of locally bound own text.
//! An SDK response is not authenticated lifecycle observation.
use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use whatsapp_rust::{
    EditRequest, Jid, MessageRef,
    prelude::{Client, MessageBuilderExt, wa},
};

use crate::{
    relations::local,
    text::{Routes, own_group_may_revoke},
    wire::{MutationAction, OwnCommand, Scope, SendOutcome},
};

fn remaining(created_ms: i64, limit_ms: i64) -> Option<Duration> {
    let now = i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let age = now.saturating_sub(created_ms);
    if created_ms <= 0 || !(0..limit_ms).contains(&age) {
        return None;
    }
    Some(Duration::from_millis(
        u64::try_from((limit_ms - age).min(35_000)).ok()?,
    ))
}

fn exact_group_revoke(message: &wa::Message, chat: &Jid, target: &str) -> bool {
    use wa::message::protocol_message::Type;
    let Some(protocol) = message.protocol_message.as_option() else {
        return false;
    };
    let address = chat.to_string();
    protocol.r#type == Some(Type::Revoke)
        && protocol.edited_message.is_unset()
        && protocol.key.as_option().is_some_and(|key| {
            key.remote_jid.as_deref() == Some(address.as_str())
                && key.id.as_deref() == Some(target)
                && key.from_me == Some(true)
                && key.participant.is_none()
        })
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    command: OwnCommand,
) -> SendOutcome {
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
    let Some(id) = routes.open_own_id(
        &account,
        &command.peer,
        &command.key,
        group,
        command.capsule,
    ) else {
        return SendOutcome::NotStarted;
    };
    let limit_ms = match &command.action {
        MutationAction::Edit(_) if group => return SendOutcome::NotStarted,
        MutationAction::Edit(_) => 15 * 60 * 1000,
        MutationAction::Revoke => 48 * 60 * 60 * 1000,
        MutationAction::RemovedForMe => return SendOutcome::NotStarted,
    };
    if remaining(command.created_ms, limit_ms).is_none() {
        return SendOutcome::NotStarted;
    }
    if let Some(group) = &command.group
        && (!own_group_may_revoke(&client, &chat, group.observed_subject.as_deref()).await
            || !live())
    {
        return SendOutcome::NotStarted;
    }
    let Some(budget) = remaining(command.created_ms, limit_ms) else {
        return SendOutcome::NotStarted;
    };
    let expected = group.then(|| id.clone());
    // This is always the Sender variant. For groups the SDK intentionally
    // omits participant for a sender revoke; never request admin authority.
    let Ok(target) = MessageRef::new(&chat, id, None, true) else {
        return SendOutcome::NotStarted;
    };
    let action = async {
        match command.action {
            MutationAction::Edit(body) => {
                client
                    .edit_message(EditRequest::new(target, wa::Message::text(body)))
                    .await
            }
            MutationAction::Revoke => client.revoke_message(&target).await,
            MutationAction::RemovedForMe => {
                unreachable!("private removal is not an own-row action")
            }
        }
    };
    match tokio::time::timeout(budget, action).await {
        Ok(Ok(result))
            if result.to == chat
                && expected.as_ref().is_none_or(|id| {
                    live() && exact_group_revoke(&result.message, &chat, id.as_str())
                }) =>
        {
            SendOutcome::HandedToConnection
        }
        _ => SendOutcome::Unknown,
    }
}
