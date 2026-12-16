//! An explicit single-contact privacy IQ. No list fetch, network lookup,
//! blind toggle, optimistic status or repeat after an ambiguous result.
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;
use whatsapp_rust::{Jid, prelude::Client};

use crate::{
    group_details::connected,
    protocol_store::WorkerStore,
    relations::local,
    text::{Routes, direct},
    wire::{ContactBlockAction, ContactBlockCommand, ContactBlockOutcome, Scope},
};

async fn known_lid(client: &Client, target: &Jid, ending: &[u8; 4]) -> Option<Jid> {
    let pair = client.get_lid_pn_entry(target).await.ok()??; // local cache/backend only
    let lid = Jid::lid(pair.lid.as_ref());
    let pn = Jid::pn(pair.phone_number.as_ref());
    if !pair.phone_number.as_bytes().ends_with(ending)
        || (*target != lid && *target != pn)
        || direct(&lid).as_ref() != Some(&lid)
        || direct(&pn).as_ref() != Some(&pn)
        || local(client, &lid)
        || local(client, &pn)
    {
        return None;
    }
    let other = if target == &lid { &pn } else { &lid };
    let inverse = client.get_lid_pn_entry(other).await.ok()??;
    (pair.lid == inverse.lid && pair.phone_number == inverse.phone_number).then_some(lid)
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    command: ContactBlockCommand,
    store: Arc<WorkerStore>,
    gap: watch::Receiver<bool>,
) -> ContactBlockOutcome {
    use ContactBlockOutcome::{Acknowledged, NotStarted, Unknown};
    let live = || connected(&client, &routes, scope) && !*gap.borrow();
    if !live() {
        return NotStarted;
    }
    let Some(target) = routes.open_chat_route(&scope, &command.peer, false, command.route) else {
        return NotStarted;
    };
    let Ok(Some(lid)) = tokio::time::timeout(
        Duration::from_secs(4),
        known_lid(&client, &target, &command.ending),
    )
    .await
    else {
        return NotStarted;
    };
    if !live() {
        return NotStarted;
    }
    // Either namespace for the same contact reaches the same held LID key.
    let item = routes.digest(
        b"direct-contact-block-in-flight/v1",
        &[&scope, lid.to_string().as_bytes()],
    );
    match store.contact_block_pending(item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let Ok(fence) =
        store.reserve_contact_block(scope, item, command.action == ContactBlockAction::Block)
    else {
        return NotStarted;
    };
    if !live() {
        let _ = fence.release();
        return NotStarted;
    }
    let request = async {
        let blocking = client.blocking();
        match command.action {
            ContactBlockAction::Block => blocking.block(&lid).await,
            ContactBlockAction::Unblock => blocking.unblock(&lid).await,
        }
    };
    match tokio::time::timeout(Duration::from_secs(25), request).await {
        Ok(Ok(())) if connected(&client, &routes, scope) => {
            let _ = fence.release();
            Acknowledged
        }
        _ => Unknown, // Leave the exact hold intact, with no retry or inverse action.
    }
}
