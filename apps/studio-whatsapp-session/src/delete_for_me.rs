//! A user-private removal through the pin's normal typed app-state API. A
//! successful write is only a request result; actual masking uses the event.
use std::{
    sync::{Arc, Weak},
    time::Duration,
};

use tokio::sync::{mpsc, watch};
use whatsapp_rust::{
    MessageRef,
    prelude::{Client, Event, EventHandler, EventInterest, EventKind},
};

use crate::{
    group_details::connected,
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::{local, message_id},
    text::{Routes, direct},
    wire::{Mutation, MutationAction, ReadReceiptCommand, Scope, SendOutcome},
};

pub(crate) struct Observed {
    pub(crate) account: Scope,
    pub(crate) change: Mutation,
}
pub(crate) struct Observer {
    pub(crate) client: Weak<Client>,
    pub(crate) routes: Arc<Routes>,
    pub(crate) changes: mpsc::Sender<Observed>,
    pub(crate) gap: watch::Sender<bool>,
}

impl EventHandler for Observer {
    fn interest(&self) -> EventInterest {
        EventInterest::of(&[EventKind::DeleteMessageForMeUpdate])
    }

    fn handle_event(&self, event: Arc<Event>) {
        let Event::DeleteMessageForMeUpdate(update) = &*event else {
            return;
        };
        if *self.gap.borrow()
            || update.from_me
            || update.participant_jid.is_some()
            || !message_id(&update.message_id)
        {
            return;
        }
        let Some(client) = self.client.upgrade() else {
            return;
        };
        let Some(account) = self.routes.account_scope(&client) else {
            return;
        };
        let Some(chat) = direct(&update.chat_jid) else {
            return;
        };
        if !connected(&client, &self.routes, account) || local(&client, &chat) {
            return;
        }
        let Some(version) = update
            .action_timestamp
            .map(|ts| ts.as_millis())
            .filter(|version| *version > 0)
        else {
            return;
        };
        let peer = self.routes.peer(&account, &chat.to_string());
        let target = self
            .routes
            .message_reference(&account, &peer, &chat, &update.message_id);
        let key = self.routes.digest(
            b"received-direct-private-removal-observation/v1",
            &[&account, &peer, &target, &version.to_be_bytes()],
        );
        let change = Mutation {
            peer,
            key,
            target,
            group: false,
            own: false,
            device_revoke: false,
            group_echo_target: None,
            server_ms: version,
            authored_ms: version,
            action: MutationAction::RemovedForMe,
        };
        if self.changes.try_send(Observed { account, change }).is_err() {
            self.gap.send_replace(true);
        }
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    mut command: ReadReceiptCommand,
    store: Arc<WorkerStore>,
    gap: watch::Receiver<bool>,
) -> SendOutcome {
    use SendOutcome::{HandedToConnection, NotStarted, Unknown};
    let live = || connected(&client, &routes, account) && !*gap.borrow();
    let Some(chat) = routes.open_chat_route(&account, &command.peer, false, command.route) else {
        return NotStarted;
    };
    if !live() || local(&client, &chat) {
        return NotStarted;
    }
    let Some(id) =
        routes.open_direct_message_id(&account, &command.peer, &chat, &mut command.proof)
    else {
        return NotStarted;
    };
    let item = routes.digest(
        b"one-received-direct-delete-for-me/v1",
        &[&account, &command.peer, &command.proof.identity],
    );
    drop(command.proof);
    let Ok(message) = MessageRef::new(&chat, id, Some(&chat), false) else {
        return NotStarted;
    };

    let kind = MessageFenceKind::DeleteForMe;
    match store.message_action_pending(kind, item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let Ok(hold) = store.reserve_message_action(kind, account, item, 0) else {
        return NotStarted;
    };
    if !live() {
        let _ = hold.release();
        return NotStarted;
    }
    let api = client.chat_actions();
    // No media or timestamp guess; the account, direct chat, original ID
    // and direction are exact. Retain the hold after a possible handoff.
    match tokio::time::timeout(
        Duration::from_secs(14),
        api.delete_message_for_me(&message, false, None),
    )
    .await
    {
        Ok(Ok(())) if live() => HandedToConnection,
        _ => Unknown,
    }
}
