//! Only a reviewed direct share reaches the SDK. The opaque intent fence
//! outlives the one handoff; no upload, address-book import or replay.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{
    prelude::{Client, wa},
    protobuf::MessageField,
    send::{SendOptions, SendRequest},
};

use crate::{
    group_details::connected,
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::{local, message_id},
    text::Routes,
    wire::{
        DirectShareBody, DirectShareCommand, OutgoingContact, SendOutcome, direct_share_remaining,
    },
};

fn contact_message(card: OutgoingContact) -> wa::Message {
    // Inputs were already validated against a delimiter-free single-line
    // grammar. This carrier has exactly one FN, N and TEL; no waid or other
    // metadata, declaring a name and number is not contact/route authority.
    let OutgoingContact { name, phone } = card;
    let vcard = format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:{name}\r\nN:{name};;;;\r\nTEL:{phone}\r\nEND:VCARD\r\n"
    );
    let mut leaf = wa::message::ContactMessage::default();
    leaf.display_name = Some(name);
    leaf.vcard = Some(vcard);
    let mut message = wa::Message::default();
    message.contact_message = MessageField::some(leaf);
    message
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    command: DirectShareCommand,
) -> SendOutcome {
    use SendOutcome::{HandedToConnection, NotStarted, Unknown};
    let ticket = command.ticket;
    let account = ticket.account;
    let live = || connected(&client, &routes, account);
    let until_ns = command.until_ns;
    let current = || direct_share_remaining(until_ns).is_some();
    if !command.valid() || !live() || !current() {
        return NotStarted;
    }
    let Some(chat) = routes.open_chat_route(&account, &ticket.peer, false, command.route) else {
        return NotStarted;
    };
    if local(&client, &chat) {
        return NotStarted;
    }
    let (kind, item) = match &command.body {
        DirectShareBody::Location(point) => (
            MessageFenceKind::DirectStaticLocation,
            routes.digest(
                b"direct-static-location-intent/v1",
                &[
                    &account,
                    &ticket.peer,
                    &point.latitude_e5.to_be_bytes(),
                    &point.longitude_e5.to_be_bytes(),
                ],
            ),
        ),
        DirectShareBody::Contact(card) => (
            MessageFenceKind::DirectContactShare,
            routes.digest(
                b"direct-contact-card-intent/v1",
                &[
                    &account,
                    &ticket.peer,
                    card.name.as_bytes(),
                    card.phone.as_bytes(),
                ],
            ),
        ),
    };
    match store.message_action_pending(kind, item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let id = client.generate_message_id();
    if !message_id(id.as_str()) {
        return NotStarted;
    }
    // This record contains only an account/scope-bound keyed commitment.
    let Ok(fence) = store.reserve_message_action(kind, account, item, 0) else {
        return NotStarted;
    };

    let message = match command.body {
        DirectShareBody::Location(point) => {
            let mut leaf = wa::message::LocationMessage::default();
            leaf.degrees_latitude = Some(f64::from(point.latitude_e5) / 100_000.0);
            leaf.degrees_longitude = Some(f64::from(point.longitude_e5) / 100_000.0);
            let mut message = wa::Message::default();
            message.location_message = MessageField::some(leaf);
            message
        }
        DirectShareBody::Contact(card) => contact_message(card),
    };
    if !live() || !current() {
        return if fence.release().is_ok() {
            NotStarted
        } else {
            Unknown
        };
    }
    // The pinned classifier selects "location" or "vcard". No type override,
    // contact lookup, or changes to normal SDK session/device resolution.
    let request = SendRequest::new(&chat, message.clone())
        .with_options(SendOptions::default().with_message_id(id.clone()));
    match tokio::time::timeout(Duration::from_secs(30), client.send(request)).await {
        Ok(Ok(result))
            if result.to == chat
                && result.message_id == id
                && result.message.as_ref() == &message
                && live() =>
        {
            HandedToConnection
        }
        _ => Unknown,
    }
}
