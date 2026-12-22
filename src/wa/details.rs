//! Extract display metadata during background reads, including old imports.
use super::*;
use crate::model::{Details, LinkCard};

/// The text of a business message or an answer to one, for rows stored
/// before wasabi could read them.
pub fn business_body(raw: &[u8]) -> Option<String> {
    let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw).ok()?;
    if is_once(&message) {
        return None;
    }
    let base = message.get_base_message();
    interactive::read(base)
        .and_then(|b| b.body)
        .or_else(|| interactive::reply_text(base))
}

pub fn details(kind: Kind, body: Option<&str>, raw: Option<&[u8]>) -> Details {
    let mut out = Details::default();
    let link = if kind == Kind::Text {
        let link = body
            .filter(|s| s.contains("http") || s.contains("www."))
            .and_then(|text| crate::format::parse(text).links.into_iter().next())
            .map(|(_, url)| url);
        // Plain text needs decoding only for a Status post's colours.
        if link.is_none() && raw.is_none() {
            return out;
        }
        link
    } else {
        None
    };
    let message = raw.and_then(|bytes| {
        <wa::Message as waproto::protobuf::Message>::decode_from_slice(bytes).ok()
    });
    let base = message
        .as_ref()
        .filter(|m| !is_once(m))
        .map(|m| m.get_base_message());
    if let Some(url) = link
        && let Ok(parsed) = url::Url::parse(&url)
        && matches!(parsed.scheme(), "https" | "http")
        && let Some(host) = parsed.host_str()
    {
        // Never navigate to a different URL supplied only by the card.
        let card = base
            .and_then(|m| m.extended_text_message.as_option())
            .filter(|c| {
                c.matched_text
                    .as_deref()
                    .is_some_and(|s| s == url || Some(s) == url.strip_prefix("https://"))
            });
        let short = |s: Option<&str>| {
            s.unwrap_or_default()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(180)
                .collect()
        };
        out.link = Some(LinkCard {
            host: host.into(),
            title: short(card.and_then(|c| c.title.as_deref())),
            description: short(card.and_then(|c| c.description.as_deref())),
            thumbnail: card
                .and_then(|c| c.jpeg_thumbnail.as_deref())
                .filter(|t| t.len() <= 128 * 1024)
                .map(Arc::from),
            url,
        });
    }
    let Some(base) = base else { return out };
    if kind == Kind::Contact {
        out.contacts = vcard::shared(base);
    }
    out.interactive = interactive::read(base)
        .map(|b| b.ui)
        .filter(|ui| !ui.is_empty());
    if kind == Kind::Text {
        out.background = base
            .extended_text_message
            .as_option()
            .and_then(|t| t.background_argb);
    }
    if matches!(kind, Kind::Image | Kind::Video) {
        out.album = message
            .as_ref()
            .and_then(|m| {
                m.device_sent_message
                    .as_option()
                    .and_then(|d| d.message.as_option())
                    .or(Some(m))
            })
            .and_then(|m| m.message_context_info.as_option())
            .and_then(|c| c.message_association.as_option())
            .filter(|a| {
                a.association_type == Some(wa::message_association::AssociationType::MediaAlbum)
            })
            .and_then(|a| a.parent_message_key.as_option())
            .and_then(|k| k.id.clone())
            .filter(|id| !id.is_empty());
    }
    let header = interactive::header_media(base);
    let base = header.as_ref().unwrap_or(base);
    if let Some(doc) = base.document_message.as_option() {
        out.filename = doc.file_name.clone().or_else(|| doc.title.clone());
        out.size = doc.file_length;
    } else if let Some(audio) = base.audio_message.as_option() {
        out.seconds = audio.seconds;
        out.waveform = audio
            .waveform
            .as_deref()
            .unwrap_or_default()
            .iter()
            .take(64)
            .copied()
            .collect();
    } else if let Some(photo) = base.image_message.as_option() {
        out.size = photo.file_length;
    } else if let Some(video) = base
        .video_message
        .as_option()
        .or_else(|| base.ptv_message.as_option())
    {
        out.seconds = video.seconds;
        out.size = video.file_length;
        out.gif = video.gif_playback == Some(true);
        out.shape = video
            .width
            .zip(video.height)
            .filter(|(w, h)| *w > 0 && *h > 0);
        out.thumbnail = video
            .jpeg_thumbnail
            .as_deref()
            .filter(|t| !t.is_empty() && t.len() <= 128 * 1024)
            .map(Arc::from);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use waproto::protobuf::{Message, MessageField};

    #[test]
    fn album_children_keep_their_parent() {
        let mut photo = wa::Message::default();
        photo.image_message = MessageField::some(Default::default());
        let mut parent = wa::MessageKey::default();
        parent.id = Some("parent".into());
        let m = wacore::proto_helpers::wrap_as_album_child(photo, parent);
        assert_eq!(
            details(Kind::Image, None, Some(&m.encode_to_vec()))
                .album
                .as_deref(),
            Some("parent")
        );
    }

    #[test]
    fn link_metadata_cannot_redirect_the_visible_link() {
        let mut m = wa::Message::default();
        let mut card = wa::message::ExtendedTextMessage::default();
        card.matched_text = Some("https://one.test".into());
        card.title = Some("One".into());
        m.extended_text_message = MessageField::some(card);
        let raw = m.encode_to_vec();
        let read = |text| details(Kind::Text, Some(text), Some(&raw)).link.unwrap();
        assert_eq!(read("https://one.test").title, "One");
        let changed = read("https://two.test");
        assert_eq!(changed.url, "https://two.test");
        assert!(changed.title.is_empty());
        assert_eq!(read("https://one.test@two.test/path").host, "two.test");
    }
}
