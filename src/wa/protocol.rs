//! What WhatsApp's own messages mean, in wasabi's words. Nothing here knows
//! of the database, the connection or the window: a message goes in, what it
//! says comes out.
use whatsapp_rust::prelude::*;
use whatsapp_rust::waproto::whatsapp as wa;

use super::{expiry, interactive, vcard};
use crate::model::{Kind, Status};
use crate::store::NewQuote;

pub(super) fn forwarded_text(body: &str) -> wa::Message {
    use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
    let mut context = wa::ContextInfo::default();
    context.is_forwarded = Some(true);
    context.forwarding_score = Some(1);
    wa::Message::text_with_context(body.to_owned(), context)
}

/// A message saved ready to send, if that's what these bytes are: our answer
/// to a business message, or one written in wasabi.
pub(super) fn stored_ready(raw: &[u8]) -> Option<wa::Message> {
    <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw)
        .ok()
        .filter(|m| {
            interactive::is_response(m)
                || m.interactive_message.is_set()
                || m.contact_message.is_set()
                || m.contacts_array_message.is_set()
        })
}

/// The code in an invite link, or the code itself.
pub(super) fn invite_code(link: &str) -> Option<&str> {
    let code = link.trim().trim_end_matches('/');
    let code = code.rsplit('/').next()?;
    let code = code.split(['?', '#']).next()?;
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric())).then_some(code)
}

/// How long a pin lasts, as WhatsApp offers it: 24 hours, 7 days or 30 days.
pub(super) fn pin_duration(secs: u32) -> whatsapp_rust::PinDuration {
    use whatsapp_rust::PinDuration;
    match secs {
        ..=86_400 => PinDuration::Hours24,
        2_592_000.. => PinDuration::Days30,
        _ => PinDuration::Days7,
    }
}

/// Canonical string form of a jid: no device part.
pub(super) fn jid(j: &Jid) -> String {
    j.to_non_ad_string()
}

pub(super) fn norm(s: &str) -> String {
    s.parse::<Jid>()
        .map(|j| j.to_non_ad_string())
        .unwrap_or_else(|_| s.to_owned())
}

pub(super) fn history_status(info: &wa::WebMessageInfo) -> Status {
    use wa::web_message_info::Status as S;
    match info.status {
        Some(S::ServerAck) => Status::Sent,
        Some(S::DeliveryAck) => Status::Delivered,
        Some(S::Read) => Status::Read,
        Some(S::Played) => Status::Played,
        Some(S::Error) => Status::Failed,
        _ => Status::Queued,
    }
}

/// The words of a call WhatsApp itself recorded.
pub(super) fn call_line(log: &wa::message::CallLogMessage, from_me: bool) -> String {
    use crate::calls::Outcome;
    use wa::message::call_log_message::CallOutcome;
    let seconds = log.duration_secs.unwrap_or(0).clamp(0, u32::MAX.into()) as u32;
    let outcome = match log.call_outcome {
        Some(CallOutcome::MISSED) if from_me => Outcome::NoAnswer,
        Some(CallOutcome::MISSED | CallOutcome::SILENCED_BY_DND)
        | Some(CallOutcome::SILENCED_UNKNOWN_CALLER) => Outcome::Missed,
        Some(CallOutcome::FAILED) => Outcome::Failed,
        Some(CallOutcome::REJECTED) => Outcome::Declined,
        Some(CallOutcome::ACCEPTED_ELSEWHERE) => Outcome::Elsewhere,
        _ => Outcome::Answered(seconds),
    };
    crate::calls::describe(log.is_video == Some(true), outcome)
}

/// A poll's options, in order, if this is a poll.
pub(super) fn poll_options(message: &wa::Message) -> Option<Vec<String>> {
    poll_def(message).map(|(options, _)| options)
}

/// A poll's options and how many each voter may choose (0 for any).
pub(super) fn poll_def(message: &wa::Message) -> Option<(Vec<String>, u32)> {
    let base = message.get_base_message();
    [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
    ]
    .into_iter()
    .find_map(|p| p.as_option())
    .map(|p| {
        let options = p
            .options
            .iter()
            .map(|o| o.option_name.clone().unwrap_or_default())
            .collect();
        (options, p.selectable_options_count.unwrap_or(0))
    })
}

/// Which options, by number, a vote's option hashes stand for.
pub(super) fn chosen(options: &[String], hashes: &[Vec<u8>]) -> Vec<usize> {
    use whatsapp_rust::wacore::poll::compute_option_hash;
    options
        .iter()
        .enumerate()
        .filter(|(_, name)| {
            let hash = compute_option_hash(name);
            hashes.iter().any(|h| h.as_slice() == hash.as_slice())
        })
        .map(|(ix, _)| ix)
        .collect()
}

/// What a reply quotes, if this message is one.
pub(super) fn quote_of(message: &wa::Message) -> Option<NewQuote> {
    let context = message.context_info()?;
    let msg_id = context.stanza_id.clone().filter(|id| !id.is_empty())?;
    let preview = match context.quoted_message.as_option().map(classify) {
        Some(Content::Show(kind, body)) => crate::store::preview(kind, body.as_deref()),
        _ => "Message".to_owned(),
    };
    Some(NewQuote {
        msg_id,
        sender: context.participant.as_deref().map(norm),
        preview,
        // Only a group's message can be answered in another chat.
        chat: context
            .remote_jid
            .as_deref()
            .map(norm)
            .filter(|chat| chat.ends_with("@g.us")),
    })
}

/// What a protocol message points at.
pub(super) struct Target {
    pub(super) id: String,
    /// The target was written by whoever sent this revoke or edit.
    pub(super) by_sender: bool,
    pub(super) participant: Option<String>,
}

impl Target {
    pub(super) fn from_key(key: &wa::MessageKey) -> Option<Target> {
        Some(Target {
            id: key.id.clone()?,
            by_sender: key.from_me.unwrap_or(false),
            participant: key.participant.as_deref().map(norm),
        })
    }

    /// The original author: named in the key for group admin actions,
    /// otherwise whoever sent the revoke or edit.
    pub(super) fn author(&self, sender: &str, from_me: bool) -> (String, bool) {
        match &self.participant {
            Some(p) if !self.by_sender => (p.clone(), false),
            _ => (sender.to_owned(), from_me),
        }
    }
}

/// How long a pin lasts when its message doesn't say: WhatsApp's default.
pub(super) const DEFAULT_PIN_SECS: u32 = 7 * 24 * 60 * 60;

pub(super) enum Content {
    Show(Kind, Option<String>),
    Revoke(Target),
    Edit {
        target: Target,
        body: String,
        ts_ms: i64,
    },
    /// A message pinned in its chat for this many seconds, or unpinned
    /// (None), at this time in milliseconds.
    Pin {
        id: String,
        secs: Option<u32>,
        ts_ms: i64,
    },
    /// A reaction to the message with this id. An empty emoji removes it.
    React {
        id: String,
        emoji: String,
        ts_ms: i64,
    },
    /// Someone keeps a message that would disappear, or no longer does.
    Keep {
        id: String,
        keep: bool,
        ts_ms: i64,
    },
    /// An encrypted vote on the poll with this id.
    Vote {
        poll_id: String,
        payload: Vec<u8>,
        iv: Vec<u8>,
        ts_ms: i64,
    },
    Skip,
}

/// The SDK follows device and ephemeral envelopes for legacy view-once
/// wrappers. A media item may itself be inside an album or another envelope.
pub(super) fn is_once(m: &wa::Message) -> bool {
    if m.is_view_once()
        || m.get_base_message()
            .ptv_message
            .as_option()
            .is_some_and(|v| v.view_once == Some(true))
    {
        return true;
    }
    macro_rules! nested {
        ($($field:ident),+) => {
            $(m.$field.as_option().and_then(|w|w.message.as_option()).is_some_and(is_once))||+
        };
    }
    nested!(
        device_sent_message,
        ephemeral_message,
        associated_child_message,
        document_with_caption_message,
        group_mentioned_message,
        bot_invoke_message,
        poll_creation_option_image_message,
        event_cover_image,
        group_status_message,
        group_status_message_v2,
        group_status_mention_message,
        status_add_yours,
        status_mention_message,
        question_message,
        question_reply_message,
        spoiler_message,
        lottie_sticker_message,
        audio_sticker_message,
        limit_sharing_message,
        newsletter_admin_profile_message,
        newsletter_admin_profile_message_v2,
        poll_creation_message_v4,
        bot_forwarded_message,
        edited_message
    )
}

/// A reply can carry a full copy of another message in its context.
pub(super) fn contains_once(message: &wa::Message) -> bool {
    let mut current = Some(message);
    while let Some(m) = current {
        if is_once(m) {
            return true;
        }
        current = m.context_info().and_then(|c| c.quoted_message.as_option());
    }
    false
}

pub(super) fn stored_bytes(message: &wa::Message) -> Option<Vec<u8>> {
    (!contains_once(message)).then(|| waproto::protobuf::Message::encode_to_vec(message))
}

pub(super) fn classify(message: &wa::Message) -> Content {
    use wa::message::protocol_message::Type;

    if is_once(message) {
        return Content::Show(Kind::ViewOnce, None);
    }

    let base = message.get_base_message();
    if let Some(pm) = base.protocol_message.as_option() {
        let target = pm.key.as_option().and_then(Target::from_key);
        return match (pm.r#type, target) {
            (Some(Type::Revoke), Some(t)) => Content::Revoke(t),
            (Some(Type::MessageEdit), Some(t)) => {
                let body = pm.edited_message.as_option().and_then(text_of);
                body.map_or(Content::Skip, |body| Content::Edit {
                    target: t,
                    body,
                    ts_ms: pm.timestamp_ms.unwrap_or(0),
                })
            }
            _ => Content::Skip,
        };
    }

    let owned = |s: Option<&str>| s.filter(|s| !s.is_empty()).map(str::to_owned);
    if let Some(text) = base.text_content() {
        return Content::Show(Kind::Text, Some(text.to_owned()));
    }
    if let Some(m) = base.image_message.as_option() {
        return Content::Show(Kind::Image, owned(m.caption.as_deref()));
    }
    if let Some(m) = base.video_message.as_option() {
        return Content::Show(Kind::Video, owned(m.caption.as_deref()));
    }
    // Round video notes.
    if let Some(m) = base.ptv_message.as_option() {
        return Content::Show(Kind::Video, owned(m.caption.as_deref()));
    }
    if let Some(m) = base.audio_message.as_option() {
        let kind = if m.ptt.unwrap_or(false) {
            Kind::Voice
        } else {
            Kind::Audio
        };
        return Content::Show(kind, None);
    }
    if let Some(m) = base.document_message.as_option() {
        return Content::Show(
            Kind::Document,
            owned(m.caption.as_deref()).or_else(|| owned(m.file_name.as_deref())),
        );
    }
    if base.sticker_message.is_set() || base.lottie_sticker_message.is_set() {
        return Content::Show(Kind::Sticker, None);
    }
    if base.contact_message.is_set() || base.contacts_array_message.is_set() {
        return Content::Show(Kind::Contact, vcard::summary(&vcard::shared(base)));
    }
    if let Some(m) = base.location_message.as_option() {
        return Content::Show(Kind::Location, owned(m.name.as_deref()));
    }
    if base.live_location_message.is_set() {
        return Content::Show(Kind::Location, None);
    }
    for poll in [
        &base.poll_creation_message,
        &base.poll_creation_message_v2,
        &base.poll_creation_message_v3,
    ] {
        if let Some(p) = poll.as_option() {
            return Content::Show(Kind::Poll, owned(p.name.as_deref()));
        }
    }
    if let Some(m) = base.event_message.as_option() {
        return Content::Show(Kind::Event, owned(m.name.as_deref()));
    }
    if let Some(log) = base.call_log_messsage.as_option() {
        return Content::Show(Kind::Call, Some(call_line(log, false)));
    }
    if let Some(m) = base.group_invite_message.as_option() {
        let name = m.group_name.as_deref().unwrap_or("a group");
        return Content::Show(Kind::Text, Some(format!("Invitation to join {name}")));
    }
    // Messages from businesses and bots, and the answers to them.
    if let Some(business) = interactive::read(base) {
        let kind = match interactive::header_media(base) {
            Some(m) if m.image_message.is_set() => Kind::Image,
            Some(m) if m.video_message.is_set() => Kind::Video,
            Some(_) => Kind::Document,
            None => Kind::Text,
        };
        return Content::Show(kind, business.body);
    }
    if let Some(text) = interactive::reply_text(base) {
        return Content::Show(Kind::Text, Some(text));
    }
    if let Some(p) = base.pin_in_chat_message.as_option() {
        use wa::message::pin_in_chat_message::Type;
        let id = p.key.as_option().and_then(|k| k.id.clone());
        // The duration rides on the message that carries the pin.
        let secs = [message, base]
            .iter()
            .find_map(|m| {
                m.message_context_info
                    .as_option()
                    .and_then(|c| c.message_add_on_duration_in_secs)
            })
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_PIN_SECS);
        return match (id, p.r#type) {
            (Some(id), Some(Type::PinForAll)) => Content::Pin {
                id,
                secs: Some(secs),
                ts_ms: p.sender_timestamp_ms.unwrap_or(0),
            },
            (Some(id), Some(Type::UnpinForAll)) => Content::Pin {
                id,
                secs: None,
                ts_ms: p.sender_timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    if let Some(k) = base.keep_in_chat_message.as_option() {
        let id = k.key.as_option().and_then(|k| k.id.clone());
        return match (id, expiry::keeps(k.keep_type)) {
            (Some(id), Some(keep)) => Content::Keep {
                id,
                keep,
                ts_ms: k.timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    if let Some(r) = base.reaction_message.as_option() {
        let id = r.key.as_option().and_then(|k| k.id.clone());
        return match id {
            Some(id) => Content::React {
                id,
                emoji: r.text.clone().unwrap_or_default(),
                ts_ms: r.sender_timestamp_ms.unwrap_or(0),
            },
            None => Content::Skip,
        };
    }
    if let Some(u) = base.poll_update_message.as_option() {
        let poll_id = u
            .poll_creation_message_key
            .as_option()
            .and_then(|k| k.id.clone());
        let vote = u.vote.as_option();
        return match (
            poll_id,
            vote.and_then(|v| v.enc_payload.clone()),
            vote.and_then(|v| v.enc_iv.clone()),
        ) {
            (Some(poll_id), Some(payload), Some(iv)) => Content::Vote {
                poll_id,
                payload,
                iv,
                ts_ms: u.sender_timestamp_ms.unwrap_or(0),
            },
            _ => Content::Skip,
        };
    }
    // Bookkeeping that isn't a message of its own: encrypted reactions (from
    // announcement groups), poll votes, pins, album headers,
    // encrypted edits and key material.
    if base.enc_reaction_message.is_set()
        || base.poll_update_message.is_set()
        || base.pin_in_chat_message.is_set()
        || base.album_message.is_set()
        || base.secret_encrypted_message.is_set()
        || base.enc_event_response_message.is_set()
        || base.enc_comment_message.is_set()
        || base.message_history_notice.is_set()
        || base.group_root_key_share.is_set()
        || base.root_secret_distribute_message.is_set()
        || base.sticker_sync_rmr_message.is_set()
        || is_only_noise(base)
    {
        return Content::Skip;
    }
    log::info!(
        "unsupported message type (proto fields {:?})",
        top_level_fields(&waproto::protobuf::Message::encode_to_vec(base))
    );
    Content::Show(Kind::Unsupported, None)
}

/// The top-level protobuf field numbers present in an encoded message. Used
/// to log which message types wasabi doesn't handle yet, without logging any
/// content.
pub(super) fn top_level_fields(mut bytes: &[u8]) -> Vec<u64> {
    fn varint(b: &mut &[u8]) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = b.split_first()?;
            *b = rest;
            v |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
    let mut fields = Vec::new();
    while let Some(tag) = varint(&mut bytes) {
        fields.push(tag >> 3);
        let skip = match tag & 7 {
            0 => varint(&mut bytes).map(|_| 0),
            1 => Some(8),
            2 => varint(&mut bytes).map(|n| n as usize),
            5 => Some(4),
            _ => None,
        };
        match skip {
            Some(n) if n <= bytes.len() => bytes = &bytes[n..],
            _ => break,
        }
    }
    fields
}

pub(super) fn text_of(m: &wa::Message) -> Option<String> {
    m.text_content()
        .or_else(|| m.get_caption())
        .map(str::to_owned)
}

/// True when a message carries nothing but delivery metadata.
pub(super) fn is_only_noise(m: &wa::Message) -> bool {
    let mut rest = m.clone();
    rest.message_context_info = Default::default();
    rest.sender_key_distribution_message = Default::default();
    rest == wa::Message::default()
}
