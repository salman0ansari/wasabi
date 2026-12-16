//! Explicit ordinary direct static pin. No app replay, upload, raw
//! sending protocol, or coordinate/name/address logging.
use std::{sync::Arc, time::Duration};

use whatsapp_rust::{
    prelude::{Client, wa},
    send::{SendOptions, SendRequest},
};

use crate::{
    group_details::connected,
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::{local, message_id},
    text::Routes,
    wire::{SendOutcome, StaticLocationCommand, location_review_remaining},
};

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    command: StaticLocationCommand,
) -> SendOutcome {
    use SendOutcome::{HandedToConnection, NotStarted, Unknown};
    let ticket = command.ticket;
    let account = ticket.account;
    let live = || connected(&client, &routes, account);
    let until_ns = command.until_ns;
    let current = || location_review_remaining(until_ns).is_some();
    if !command.valid() || !live() || !current() {
        return NotStarted;
    }
    let Some(chat) = routes.open_chat_route(&account, &ticket.peer, false, command.route) else {
        return NotStarted;
    };
    if local(&client, &chat) {
        return NotStarted;
    }
    let point = command.point;
    let item = routes.digest(
        b"direct-static-location-intent/v1",
        &[
            &account,
            &ticket.peer,
            &point.latitude_e5.to_be_bytes(),
            &point.longitude_e5.to_be_bytes(),
        ],
    );
    let kind = MessageFenceKind::DirectStaticLocation;
    match store.message_action_pending(kind, item) {
        Ok(false) => (),
        Ok(true) => return Unknown,
        Err(_) => return NotStarted,
    }
    let id = client.generate_message_id();
    if !message_id(id.as_str()) {
        return NotStarted;
    }
    // The path and record hold only opaque account/intent proof; neither
    // the coordinates nor a phone number/remote handle is written there.
    let Ok(fence) = store.reserve_message_action(kind, account, item, 0) else {
        return NotStarted;
    };
    if !live() || !current() {
        return if fence.release().is_ok() {
            NotStarted
        } else {
            Unknown
        };
    }

    let mut leaf = wa::message::LocationMessage::default();
    leaf.degrees_latitude = Some(f64::from(point.latitude_e5) / 100_000.0);
    leaf.degrees_longitude = Some(f64::from(point.longitude_e5) / 100_000.0);
    let mut message = wa::Message::default();
    message.location_message = waproto::protobuf::MessageField::some(leaf);
    // The pinned classifier recognizes a top-level LocationMessage as
    // static location. No type override, context, URL, preview, or extra
    // fields; ordinary SDK session/device resolution remains unchanged.
    let request = SendRequest::new(&chat, message.clone())
        .with_options(SendOptions::default().with_message_id(id.clone()));
    match tokio::time::timeout(Duration::from_secs(30), client.send(request)).await {
        Ok(Ok(result))
            if result.to == chat
                && result.message_id == id
                && result.message.as_ref() == &message
                && live() =>
        {
            // A normal handoff is not delivery or an independent message
            // echo. On this side of the call the exact hold always survives.
            HandedToConnection
        }
        _ => Unknown,
    }
}
