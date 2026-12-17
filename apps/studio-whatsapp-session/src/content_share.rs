//! One manually reviewed direct or ordinary group content send. The
//! opaque intent fence outlives the handoff; no upload, replay or lookup
//! before the user has confirmed the exact text, point or contact fields.
use std::{sync::Arc, time::Duration};

use tokio::sync::watch;
use whatsapp_rust::{
    prelude::{Client, wa},
    protobuf::MessageField,
    send::{SendOptions, SendRequest},
    types::message::AddressingMode,
};

use crate::{
    group_details::{connected, fresh_metadata},
    group_device_echo::held_member,
    own_forward,
    polls::matching_exact_group_routing,
    protocol_store::{MessageFenceKind, WorkerStore},
    relations::{local, message_id},
    text::{Routes, group_can_post},
    wire::{
        ContentShareBody, ContentShareCommand, ContentShareTicket, OutgoingContact, Scope,
        SendOutcome, content_share_remaining,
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

struct GroupAuthority {
    stamp: (u64, u64),
    mode: AddressingMode,
    device: Scope,
}

impl GroupAuthority {
    fn current(
        &self,
        client: &Client,
        routes: &Routes,
        store: &WorkerStore,
        target: ContentShareTicket,
    ) -> bool {
        matches!(store.group_leave_attempted(target.peer), Ok(false))
            && held_member(client, routes, &target.account, &target.peer, self.mode)
                .is_some_and(|(_, device)| device == self.device)
            && routes.group_echo.observation_stamp() == Some(self.stamp)
    }
}

pub(crate) async fn submit(
    client: Arc<Client>,
    routes: Arc<Routes>,
    store: Arc<WorkerStore>,
    command: ContentShareCommand,
    removal_gap: watch::Receiver<bool>,
) -> SendOutcome {
    use SendOutcome::{HandedToConnection, NotStarted, Unknown};
    let ticket = command.ticket;
    let account = ticket.account;
    let live = || connected(&client, &routes, account);
    let until_ns = command.until_ns;
    let current = || content_share_remaining(until_ns).is_some();
    if !command.valid() || !live() || !current() {
        return NotStarted;
    }
    let Some(chat) = routes.open_chat_route(&account, &ticket.peer, ticket.group, command.route)
    else {
        return NotStarted;
    };
    if !ticket.group && local(&client, &chat) {
        return NotStarted;
    }
    let forward_target = match &command.body {
        ContentShareBody::Forward(forward) => Some((forward.peer, forward.key)),
        _ => None,
    };
    let group_forward = ticket.group && forward_target.is_some();
    let forward_live = || {
        forward_target.is_none_or(|target| routes.own_forward.permits(account, target))
            && (!group_forward || (!*removal_gap.borrow() && store.verify_cwd().is_ok()))
    };
    if !forward_live() {
        return NotStarted;
    }
    let (kind, item) = match &command.body {
        ContentShareBody::Forward(forward) => {
            // A direct forward and a group forward are different intents.
            // Neither can release the other's existing persistent hold.
            let domain: &[u8] = if group_forward {
                b"own-ordinary-direct-text-forward-to-group/v1"
            } else {
                b"own-ordinary-direct-text-forward/v1"
            };
            (
                MessageFenceKind::OwnTextForward,
                routes.digest(
                    domain,
                    &[&account, &forward.peer, &forward.key, &ticket.peer],
                ),
            )
        }
        ContentShareBody::Location(point) if ticket.group => (
            MessageFenceKind::GroupStaticLocation,
            routes.digest(
                b"ordinary-group-static-location-intent/v1",
                &[
                    &account,
                    &ticket.peer,
                    &point.latitude_e5.to_be_bytes(),
                    &point.longitude_e5.to_be_bytes(),
                ],
            ),
        ),
        ContentShareBody::Location(point) => (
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
        ContentShareBody::Contact(card) => (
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
    let group = if ticket.group {
        let Some(subject) = command.group_subject.as_deref() else {
            return NotStarted;
        };
        if !matches!(store.group_leave_attempted(ticket.peer), Ok(false)) {
            return NotStarted;
        }
        let Some(stamp) = routes.group_echo.observation_stamp() else {
            return NotStarted;
        };
        let Some((metadata, own)) = fresh_metadata(&client, &routes, account, &chat).await else {
            return NotStarted;
        };
        let mode = metadata.addressing_mode;
        if !current()
            || !forward_live()
            || !group_can_post(&metadata, &chat, Some(subject), true)
            || (group_forward && metadata.subject.as_deref() != Some(subject))
            || !(2..=256).contains(&metadata.participants.len())
            || metadata.participants.iter().any(|member| match mode {
                AddressingMode::Pn => !member.jid.is_pn(),
                AddressingMode::Lid => !member.jid.is_lid(),
            })
        {
            return NotStarted;
        }
        let Some((primary, device)) = held_member(&client, &routes, &account, &ticket.peer, mode)
        else {
            return NotStarted;
        };
        let authority = GroupAuthority {
            stamp,
            mode,
            device,
        };
        if metadata
            .participants
            .get(own)
            .is_none_or(|member| member.jid != primary)
            || !authority.current(&client, &routes, &store, ticket)
            || !matching_exact_group_routing(&client, &chat, &metadata).await
        {
            return NotStarted;
        }
        Some(authority)
    } else {
        None
    };
    let ready = || {
        live()
            && current()
            && forward_live()
            && group
                .as_ref()
                .is_none_or(|authority| authority.current(&client, &routes, &store, ticket))
    };
    if !ready() {
        return NotStarted;
    }
    let id = client.generate_message_id();
    if !message_id(id.as_str()) {
        return NotStarted;
    }
    let message = match command.body {
        ContentShareBody::Location(point) => {
            let mut leaf = wa::message::LocationMessage::default();
            leaf.degrees_latitude = Some(f64::from(point.latitude_e5) / 100_000.0);
            leaf.degrees_longitude = Some(f64::from(point.longitude_e5) / 100_000.0);
            let mut message = wa::Message::default();
            message.location_message = MessageField::some(leaf);
            message
        }
        ContentShareBody::Contact(card) => contact_message(card),
        ContentShareBody::Forward(forward) => {
            let Some(message) = own_forward::message(&client, &routes, account, &chat, *forward)
            else {
                return NotStarted;
            };
            message
        }
    };
    // This record contains only an account/scope-bound keyed commitment.
    let Ok(fence) = store.reserve_message_action(kind, account, item, 0) else {
        return NotStarted;
    };
    if !ready() {
        return if fence.release().is_ok() {
            NotStarted
        } else {
            Unknown
        };
    }
    // The pinned classifier selects the ordinary message type. No override,
    // contact lookup, or changes to normal SDK session/device resolution.
    // For a group the standard same-ID uncovered-device repair is still
    // SDK behavior. The app never repeats an ambiguous send, and there is
    // no provider transaction combining the group membership read and send.
    let request = SendRequest::new(&chat, message.clone())
        .with_options(SendOptions::default().with_message_id(id.clone()));
    match tokio::time::timeout(Duration::from_secs(30), client.send(request)).await {
        Ok(Ok(result))
            if result.to == chat
                && result.message_id == id
                && result.message.as_ref() == &message
                && live()
                && forward_live()
                && group.as_ref().is_none_or(|proof| {
                    result.recipient_fanout.is_none()
                        && proof.current(&client, &routes, &store, ticket)
                }) =>
        {
            HandedToConnection
        }
        _ => Unknown,
    }
}
