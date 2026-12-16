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
    wire::{Mutation, MutationAction, OwnPrivateRemoval, ReadReceiptCommand, Scope, SendOutcome},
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
            || update.participant_jid.is_some()
            || (update.from_me && update.action.delete_media != Some(false))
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
        if !connected(&client, &self.routes, account)
            || local(&client, &chat)
            || (update.from_me && chat != update.chat_jid)
        {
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
        let (target, observation_domain): (Scope, &[u8]) = if update.from_me {
            (
                self.routes.receipt_key(&account, &peer, &update.message_id),
                b"own-direct-private-removal-observation/v1",
            )
        } else {
            (
                self.routes
                    .message_reference(&account, &peer, &chat, &update.message_id),
                b"received-direct-private-removal-observation/v1",
            )
        };
        let key = self.routes.digest(
            observation_domain,
            &[&account, &peer, &target, &version.to_be_bytes()],
        );
        let change = Mutation {
            peer,
            key,
            target,
            group: false,
            own: update.from_me,
            device_revoke: false,
            group_echo_target: None,
            server_ms: version,
            authored_ms: version,
            action: MutationAction::RemovedForMe,
        };
        if update.from_me {
            self.routes.own_forward.observe(account, &change);
        }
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

/// Private delete of our exact previously bound outgoing direct text. The
/// receipt and route are re-opened under the current connector's held keys.
pub(crate) async fn submit_own(
    client: Arc<Client>,
    routes: Arc<Routes>,
    account: Scope,
    command: OwnPrivateRemoval,
    store: Arc<WorkerStore>,
    gap: watch::Receiver<bool>,
) -> SendOutcome {
    use SendOutcome::{HandedToConnection, NotStarted, Unknown};
    let live =
        || connected(&client, &routes, account) && !*gap.borrow() && store.verify_cwd().is_ok();
    let claim = (command.peer, command.key);
    let eligible = || live() && routes.own_forward.permits(account, claim);
    let Some(chat) = routes.open_chat_route(&account, &command.peer, false, command.route) else {
        return NotStarted;
    };
    if !eligible() || local(&client, &chat) {
        return NotStarted;
    }
    let Some(id) = routes.open_own_id(
        &account,
        &command.peer,
        &command.key,
        false,
        command.capsule,
    ) else {
        return NotStarted;
    };
    let Ok(target) = MessageRef::new(&chat, id, None, true) else {
        return NotStarted;
    };
    let item = routes.digest(
        b"one-own-direct-delete-for-me/v1",
        &[&account, &command.peer, &command.key],
    );
    let kind = MessageFenceKind::DeleteForMe;
    match store.message_action_pending(kind, item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let Ok(hold) = store.reserve_message_action(kind, account, item, 0) else {
        return NotStarted;
    };
    if !eligible() {
        let _ = hold.release();
        return NotStarted;
    }
    let api = client.chat_actions();
    // The timestamp of the original wire message was not retained. The
    // typed API allows it to be absent: no local timestamp substitutes.
    // Keep the exact opaque hold across an unconfirmed handoff or restart.
    match tokio::time::timeout(
        Duration::from_secs(14),
        api.delete_message_for_me(&target, false, None),
    )
    .await
    {
        Ok(Ok(())) if live() => HandedToConnection,
        _ => Unknown,
    }
}
