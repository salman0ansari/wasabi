//! Stickers from history, sent again from the emoji panel.
use super::*;
use waproto::protobuf::{Message, MessageField};

fn sticker(raw: &[u8]) -> Option<wa::message::StickerMessage> {
    let message = wa::Message::decode_from_slice(raw).ok()?;
    message
        .get_base_message()
        .sticker_message
        .as_option()
        .cloned()
}

/// The sticker file's hash, to show each sticker once however often it
/// was sent.
pub fn sticker_hash(raw: &[u8]) -> Option<Vec<u8>> {
    sticker(raw)?.file_sha256.filter(|h| !h.is_empty())
}

/// A stored sticker as a new message: the same file on WhatsApp's servers,
/// without the reply, mention or forward details of the one it came from.
pub fn fresh_sticker(raw: &[u8]) -> Option<Vec<u8>> {
    let mut sticker = sticker(raw)?;
    sticker.direct_path.as_ref()?;
    sticker.media_key.as_ref()?;
    sticker.context_info = MessageField::none();
    sticker.sticker_sent_ts = None;
    let mut message = wa::Message::default();
    message.sticker_message = MessageField::some(sticker);
    Some(message.encode_to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(path: Option<&str>) -> Vec<u8> {
        let mut context = wa::ContextInfo::default();
        context.is_forwarded = Some(true);
        let mut s = wa::message::StickerMessage::default();
        s.file_sha256 = Some(vec![7; 32]);
        s.media_key = Some(vec![1; 32]);
        s.direct_path = path.map(str::to_owned);
        s.context_info = MessageField::some(context);
        let mut m = wa::Message::default();
        m.sticker_message = MessageField::some(s);
        m.encode_to_vec()
    }

    #[test]
    fn a_resent_sticker_keeps_its_file_but_not_its_context() {
        let raw = stored(Some("/v/t62/abc"));
        assert_eq!(sticker_hash(&raw), Some(vec![7; 32]));
        let fresh = sticker(&fresh_sticker(&raw).unwrap()).unwrap();
        assert_eq!(fresh.direct_path.as_deref(), Some("/v/t62/abc"));
        assert_eq!(fresh.file_sha256, Some(vec![7; 32]));
        assert!(fresh.context_info.as_option().is_none());
        // Without a server path there's nothing to send again.
        assert!(fresh_sticker(&stored(None)).is_none());
        assert!(sticker_hash(b"not a message").is_none());
    }
}
