//! Authenticated ordinary extended text only. Never read a linked site,
//! decode a thumbnail, trust a title, or export the matched URI.
use whatsapp_rust::prelude::{MessageExt, ProtoMessage, wa};

use crate::{
    text::length_delimited,
    wire::{
        LinkPreview,
        link_preview_lexical::{SUMMARY_LIMIT, TITLE_LIMIT, https_host, phrase_valid},
    },
};

fn varint_bytes(value: u64) -> u32 {
    (64 - value.leading_zeros()).max(1).div_ceil(7)
}

pub(crate) fn project(message: &wa::Message, body: &str) -> Option<LinkPreview> {
    use wa::message::extended_text_message::PreviewType;
    if message.is_view_once() || message.is_forwarded() {
        return None;
    }
    let text = message.extended_text_message.as_option()?;
    if text.text.as_deref() != Some(body)
        || text.view_once == Some(true)
        || text
            .preview_type
            .is_some_and(|kind| kind != PreviewType::NONE && kind != PreviewType::IMAGE)
    {
        return None;
    }

    let matched = text.matched_text.as_deref()?;
    let host = https_host(matched)?;
    if !body.split_ascii_whitespace().any(|token| token == matched) {
        return None;
    }
    let title = text
        .title
        .as_deref()
        .filter(|s| phrase_valid(s, TITLE_LIMIT))?;
    let mut shape = length_delimited(1, body.len() as u32)
        + length_delimited(2, matched.len() as u32)
        + length_delimited(6, title.len() as u32);
    let summary = match text.description.as_deref() {
        Some(s) => {
            if s.len() > SUMMARY_LIMIT {
                return None;
            }
            shape += length_delimited(5, s.len() as u32);
            phrase_valid(s, SUMMARY_LIMIT).then_some(s)
        }
        None => None,
    };

    // Standard JPEG or encrypted thumbnail fields may be present in an
    // ordinary link preview. Recognize their bounded shape, but never
    // extract bytes, download paths, hashes or keys from the envelope.
    if let Some(jpeg) = &text.jpeg_thumbnail {
        if jpeg.len() > 24 * 1024 {
            return None;
        }
        shape += length_delimited(16, jpeg.len() as u32);
    }
    if let Some(ctx) = text.context_info.as_option() {
        // This first slice does not carry mention/quote, ephemeral,
        // forwarding, tracking, spoiler or sharing semantics.
        if ctx.encoded_len() != 0 {
            return None;
        }
        shape += length_delimited(17, 0);
    }
    if let Some(path) = &text.thumbnail_direct_path {
        if !(1..=1024).contains(&path.len()) || !path.bytes().all(|b| b.is_ascii_graphic()) {
            return None;
        }
        shape += length_delimited(19, path.len() as u32);
    }
    for (tag, value) in [
        (20, &text.thumbnail_sha256),
        (21, &text.thumbnail_enc_sha256),
        (22, &text.media_key),
    ] {
        if let Some(bytes) = value {
            if bytes.len() != 32 {
                return None;
            }
            shape += length_delimited(tag, 32);
        }
    }
    if let Some(epoch) = text.media_key_timestamp {
        let epoch = u64::try_from(epoch).ok()?;
        if epoch == 0 {
            return None;
        }
        shape += 2 + varint_bytes(epoch);
    }
    for size in [text.thumbnail_height, text.thumbnail_width]
        .into_iter()
        .flatten()
    {
        if !(1..=4096).contains(&size) {
            return None;
        }
        shape += 2 + varint_bytes(u64::from(size));
    }
    if text.preview_type.is_some() {
        shape += 2;
    }
    if text.do_not_play_inline.is_some() {
        shape += 3;
    }
    if text.view_once.is_some() {
        shape += 3;
    }
    if let Some(meta) = text.link_preview_metadata.as_option() {
        // Pinned URLMetadata carries only an experiment identifier. The
        // payment, social video and all other nested forms aren't admitted.
        let mut plain = meta
            .fb_experiment_id
            .map_or(0, |id| 1 + varint_bytes(u64::from(id)));
        if let Some(url) = meta.url_metadata.as_option() {
            let len = url
                .fb_experiment_id
                .map_or(0, |id| 1 + varint_bytes(u64::from(id)));
            if url.encoded_len() != len {
                return None;
            }
            plain += length_delimited(2, len);
        }
        if meta.encoded_len() != plain {
            return None;
        }
        shape += length_delimited(34, plain);
    }
    if text.encoded_len() != shape {
        return None;
    }
    let meta = match message.message_context_info.as_option() {
        Some(ctx) => length_delimited(35, crate::polls::ordinary_context(ctx)?),
        None => 0,
    };
    // Never unwrap, reinterpret or convert a different payload to ordinary text.
    if message.encoded_len() != length_delimited(6, shape) + meta {
        return None;
    }
    Some(LinkPreview {
        host: host.to_owned(),
        title: title.to_owned(),
        summary: summary.map(str::to_owned),
    })
}
