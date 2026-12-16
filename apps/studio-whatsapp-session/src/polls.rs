//! Only permanent, top-level regular text poll definitions from authenticated
//! live ingress. Never unwrap content or export a secret/how anyone voted.
use std::{sync::Arc, time::Duration};
use whatsapp_rust::prelude::{Client, MessageExt, ProtoMessage, wa};

use crate::{
    group_details::connected,
    protocol_store::WorkerStore,
    relations::{local, message_id},
    text::{Routes, length_delimited},
    wire::{DirectPollCommand, Poll, Scope, SendOutcome},
};

pub(crate) fn project(message: &wa::Message) -> Option<Poll> {
    if message.is_view_once() || message.is_forwarded() {
        return None;
    }
    let (tag, poll) = match (
        message.poll_creation_message.as_option(),
        message.poll_creation_message_v3.as_option(),
    ) {
        (Some(poll), None) => (49, poll),
        (None, Some(poll)) => (64, poll),
        _ => return None,
    };
    if !(2..=12).contains(&poll.options.len())
        || poll.context_info.is_set()
        || poll.correct_answer.is_set()
        || poll.end_time.is_some()
        || poll.hide_participant_name == Some(true)
        || poll.allow_add_option == Some(true)
        || poll
            .poll_content_type
            .is_some_and(|kind| kind != wa::message::PollContentType::TEXT)
        || poll
            .poll_type
            .is_some_and(|kind| kind != wa::message::PollType::POLL)
    {
        return None;
    }
    let question = poll.name.as_deref()?;
    let selectable = u8::try_from(poll.selectable_options_count?).ok()?;
    if question.len() > 384
        || (tag == 64 && selectable != 1)
        || !(1..=poll.options.len()).contains(&usize::from(selectable))
    {
        return None;
    }
    // Presence/width are checked against the pinned proto tags. Unknown
    // fields and alternate/encrypted poll types never enter the projection.
    let mut shape = length_delimited(2, question.len() as u32) + 2;
    for flag in [
        poll.poll_content_type.is_some(),
        poll.poll_type.is_some(),
        poll.hide_participant_name.is_some(),
        poll.allow_add_option.is_some(),
    ] {
        if flag {
            shape += 2;
        }
    }
    if let Some(secret) = &poll.enc_key {
        if secret.len() != 32 {
            return None;
        }
        shape += length_delimited(1, 32);
    }
    let mut options = Vec::with_capacity(poll.options.len());
    for option in &poll.options {
        let label = option.option_name.as_deref()?;
        if label.len() > 160
            || option.option_hash.is_some()
            || option.encoded_len() != length_delimited(1, label.len() as u32)
        {
            return None;
        }
        shape += length_delimited(3, option.encoded_len());
        options.push(label.to_owned());
    }
    if poll.encoded_len() != shape {
        return None;
    }
    let outer = length_delimited(tag, poll.encoded_len());
    let context = match message.message_context_info.as_option() {
        Some(context) => length_delimited(35, ordinary_context(context)?),
        None => 0,
    };
    if message.encoded_len() != outer + context {
        return None;
    }
    let result = Poll {
        question: question.to_owned(),
        options,
        selectable,
    };
    result.valid().then_some(result)
}

pub(crate) fn ordinary_context(context: &wa::MessageContextInfo) -> Option<u32> {
    let mut shape = 0;
    if let Some(devices) = context.device_list_metadata.as_option() {
        let size = devices.encoded_len();
        if size > 1024 {
            return None;
        }
        shape += length_delimited(1, size);
    }
    if let Some(version) = context.device_list_metadata_version {
        if !(0..=16).contains(&version) {
            return None;
        }
        shape += 2;
    }
    if let Some(secret) = &context.message_secret {
        if secret.len() != 32 {
            return None;
        }
        shape += length_delimited(3, 32);
    }
    if let Some(padding) = &context.padding_bytes {
        if padding.len() > 64 {
            return None;
        }
        shape += length_delimited(4, padding.len() as u32);
    }
    if let Some(version) = context.reporting_token_version {
        if !(0..=16).contains(&version) {
            return None;
        }
        // Tag 8 is one byte; accepted version fits one varint byte.
        shape += 2;
    }
    // Reject sharing restrictions, add-on expiry and all other contexts.
    (context.encoded_len() == shape).then_some(shape)
}

/// Explicit ordinary direct poll creation. The SDK returns a handoff and
/// native creation secret, not delivery. Neither that secret nor the raw
/// stanza/creator crosses the companion boundary.
pub(crate) async fn send_direct(
    client: Arc<Client>,
    routes: Arc<Routes>,
    scope: Scope,
    store: Arc<WorkerStore>,
    command: DirectPollCommand,
) -> SendOutcome {
    let live = || connected(&client, &routes, scope);
    if !command.valid() || !live() {
        return SendOutcome::NotStarted;
    }
    let Some(chat) = routes.open_chat_route(&scope, &command.peer, false, command.route) else {
        return SendOutcome::NotStarted;
    };
    if local(&client, &chat) {
        return SendOutcome::NotStarted;
    }
    // The standard helper generates its own native stanza id. Bind
    // non-replay to the exact user intent instead. This HMAC is opaque
    // and length-framed; no poll text is stored with the hold.
    let choice = [command.poll.selectable];
    let mut parts: Vec<&[u8]> = vec![
        &scope,
        &command.peer,
        &choice,
        command.poll.question.as_bytes(),
    ];
    parts.extend(command.poll.options.iter().map(|option| option.as_bytes()));
    let item = routes.digest(b"direct-regular-poll-intent/v1", &parts);
    match store.direct_poll_pending(item) {
        Ok(false) => (),
        Ok(true) => return SendOutcome::Unknown,
        Err(_) => return SendOutcome::NotStarted,
    }
    let Ok(fence) = store.reserve_direct_poll(scope, item) else {
        return SendOutcome::NotStarted;
    };
    if !live() {
        let _ = fence.release();
        return SendOutcome::NotStarted;
    }
    let api = client.polls();
    let poll = &command.poll;
    let response = tokio::time::timeout(
        Duration::from_secs(35),
        api.create(
            &chat,
            &poll.question,
            &poll.options,
            u32::from(poll.selectable),
        ),
    )
    .await;
    if let Ok(Ok(created)) = response {
        let sent = created.send_result();
        if sent.to == chat
            && local(&client, created.creator())
            && message_id(sent.message_id.as_str())
            && project(&sent.message).as_ref() == Some(poll)
            && live()
        {
            // Handoff cannot safely release this exact-intent hold: this API
            // does not supply an independently confirmed publication/echo.
            return SendOutcome::HandedToConnection;
        }
    }
    SendOutcome::Unknown
}
