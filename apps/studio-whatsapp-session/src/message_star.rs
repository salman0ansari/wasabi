//! Only authenticated received-DM message references; no reconstructed
//! outgoing/group IDs, message send, or application-level replay.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{MessageRef, prelude::Client};

use crate::{
    relations::local,
    text::Routes,
    wire::{Scope, SettingOutcome, StarCommand},
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    mut command: StarCommand,
) -> SettingOutcome {
    let Some(chat) = routes.open_chat_route(&account, &command.peer, false, command.route) else {
        return SettingOutcome::NotStarted;
    };
    if !client.is_logged_in()
        || !client.is_socket_connected()
        || routes.account_scope(&client) != Some(account)
        || local(&client, &chat)
    {
        return SettingOutcome::NotStarted;
    }
    let Some(id) =
        routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
    else {
        return SettingOutcome::NotStarted;
    };
    // The body was used only to verify the local protected ID. Never pass it
    // to the provider verb or expose the ID to Studio.
    drop(command.proof);
    let Ok(target) = MessageRef::new(&chat, id, Some(&chat), false) else {
        return SettingOutcome::NotStarted;
    };
    let write = async {
        let actions = client.chat_actions();
        if command.starred {
            actions.star_message(&target).await
        } else {
            actions.unstar_message(&target).await
        }
    };
    match tokio::time::timeout(Duration::from_secs(90), write).await {
        Ok(Ok(())) => SettingOutcome::AwaitObservation,
        _ => SettingOutcome::Unknown,
    }
}
