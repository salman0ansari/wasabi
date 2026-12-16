//! One explicit receipt for the exact saved direct message. The standard
//! SDK follows account privacy; this does not modify it or request it anew.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{MessageRef, prelude::Client};

use crate::{
    relations::local,
    text::Routes,
    wire::{ReadReceiptCommand, Scope, SendOutcome},
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    mut command: ReadReceiptCommand,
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
    let Some(id) =
        routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
    else {
        return SendOutcome::NotStarted;
    };
    drop(command.proof);
    // Same account-scoped received ID, incoming reference, exact DM. The
    // body authenticated the capsule locally and is not in the receipt.
    let Ok(target) = MessageRef::new(&chat, id, Some(&chat), false) else {
        return SendOutcome::NotStarted;
    };
    match tokio::time::timeout(Duration::from_secs(12), client.mark_message_read(&target)).await {
        Ok(Ok(())) => SendOutcome::HandedToConnection,
        _ => SendOutcome::Unknown,
    }
}
