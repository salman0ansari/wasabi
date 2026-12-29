//! The sender works on one attachment at a time. A network wait never
//! holds a database transaction and queued data is independent of the LRU.
use super::*;
use crate::media::{Attachment, Payload};
use tokio::sync::oneshot;
use wacore::download::MediaType;
use waproto::protobuf::{Message, MessageField};
use whatsapp_rust::upload::UploadResponse;

pub(super) enum Step {
    Read(MediaKey, oneshot::Sender<Result<Option<Vec<u8>>>>),
    Uploaded(MediaKey, Vec<u8>, oneshot::Sender<Result<()>>),
}

impl Step {
    pub fn run(self, store: &mut Store, cap: i64) {
        match self {
            Self::Read(key, reply) => {
                let _ = reply.send(store.write(|w| {
                    let t = w.message_target(key.row)?.context("attachment removed")?;
                    anyhow::ensure!(
                        t.msg_id == key.id && t.chat_jid == key.chat && t.from_me,
                        "attachment changed"
                    );
                    w.upload_bytes(&key)
                }));
            }
            Self::Uploaded(key, raw, reply) => {
                let _ = reply.send(store.write(|w| w.uploaded(&key, &raw, cap)));
            }
        }
    }
}

fn template(
    payload: Payload,
    length: u64,
    caption: Option<String>,
) -> (Kind, Option<String>, wa::Message) {
    let mut m = wa::Message::default();
    let (kind, body) = match payload {
        Payload::Photo {
            width,
            height,
            thumbnail,
        } => {
            let mut p = wa::message::ImageMessage::default();
            p.width = Some(width);
            p.height = Some(height);
            p.jpeg_thumbnail = Some(thumbnail);
            p.mimetype = Some("image/jpeg".into());
            p.caption = caption.clone();
            p.file_length = Some(length);
            m.image_message = MessageField::some(p);
            (Kind::Image, caption)
        }
        Payload::Sticker { animated } => {
            let mut s = wa::message::StickerMessage::default();
            s.width = Some(512);
            s.height = Some(512);
            s.is_animated = Some(animated);
            s.mimetype = Some("image/webp".into());
            s.file_length = Some(length);
            m.sticker_message = MessageField::some(s);
            (Kind::Sticker, None)
        }
        Payload::Video => {
            let mut v = wa::message::VideoMessage::default();
            v.caption = caption.clone();
            v.mimetype = Some("video/mp4".into());
            v.file_length = Some(length);
            m.video_message = MessageField::some(v);
            (Kind::Video, caption)
        }
        Payload::Document(name) => {
            let mut d = wa::message::DocumentMessage::default();
            d.file_name = Some(name.clone());
            d.title = Some(name.clone());
            d.mimetype = Some(
                if name.to_ascii_lowercase().ends_with(".pdf") {
                    "application/pdf"
                } else {
                    "application/octet-stream"
                }
                .into(),
            );
            d.file_length = Some(length);
            d.caption = caption.clone();
            m.document_message = MessageField::some(d);
            (Kind::Document, caption.or(Some(name)))
        }
        Payload::Voice { seconds, waveform } => {
            let mut a = wa::message::AudioMessage::default();
            a.seconds = Some(seconds);
            a.waveform = Some(waveform);
            a.ptt = Some(true);
            a.mimetype = Some("audio/ogg; codecs=opus".into());
            a.file_length = Some(length);
            m.audio_message = MessageField::some(a);
            (Kind::Voice, None)
        }
    };
    (kind, body, m)
}

pub(super) fn queue(
    w: &Writer<'_>,
    chat: &str,
    files: Vec<Attachment>,
    mut caption: Option<String>,
) -> Result<()> {
    if caption.is_some() {
        w.set_draft(chat, "")?;
    }
    let ts = chrono::Utc::now().timestamp();
    let add = |id: String, kind, body, m: wa::Message, bytes: &[u8]| {
        w.queue_media(
            &NewMessage {
                chat_jid: chat.to_owned(),
                msg_id: id,
                sender_jid: ME.into(),
                from_me: true,
                ts,
                kind,
                body,
                status: Status::Queued,
                count_unread: false,
                raw: Some(m.encode_to_vec()),
                quote: None,
                forwarded: false,
            },
            bytes,
        )
    };
    let images = files
        .iter()
        .filter(|f| matches!(f.payload, Payload::Photo { .. }))
        .count();
    let videos = files
        .iter()
        .filter(|f| matches!(f.payload, Payload::Video))
        .count();
    let album = if files.len() > 1 && images + videos == files.len() {
        let mut a = wa::message::AlbumMessage::default();
        a.expected_image_count = Some(images as u32);
        a.expected_video_count = Some(videos as u32);
        let mut m = wa::Message::default();
        m.album_message = MessageField::some(a);
        let mut parent = wa::MessageKey::default();
        let id = new_message_id();
        parent.id = Some(id.clone());
        parent.remote_jid = Some(chat.to_owned());
        parent.from_me = Some(true);
        add(
            id,
            Kind::Album,
            Some(format!("{} items", files.len())),
            m,
            &[],
        )?;
        Some(parent)
    } else {
        None
    };
    for file in files {
        let (kind, body, mut m) = template(file.payload, file.bytes.len() as u64, caption.take());
        if let Some(parent) = &album {
            m = wacore::proto_helpers::wrap_as_album_child(m, parent.clone());
        }
        add(new_message_id(), kind, body, m, &file.bytes)?;
    }
    Ok(())
}

pub(super) fn fill(m: &mut wa::Message, upload: UploadResponse) -> Result<()> {
    let base = if let Some(wrapper) = m.associated_child_message.as_option_mut() {
        wrapper
            .message
            .as_option_mut()
            .context("empty album item")?
    } else {
        m
    };
    macro_rules! apply {
        ($item:ident) => {
            $item.url = Some(upload.url);
            $item.direct_path = Some(upload.direct_path);
            $item.media_key = Some(upload.media_key.to_vec());
            $item.file_sha256 = Some(upload.file_sha256.to_vec());
            $item.file_enc_sha256 = Some(upload.file_enc_sha256.to_vec());
            $item.media_key_timestamp = Some(upload.media_key_timestamp);
            $item.file_length = Some(upload.file_length);
        };
    }
    if let Some(p) = base.image_message.as_option_mut() {
        apply!(p);
    } else if let Some(s) = base.sticker_message.as_option_mut() {
        apply!(s);
    } else if let Some(v) = base.video_message.as_option_mut() {
        apply!(v);
        v.streaming_sidecar = upload.streaming_sidecar;
    } else if let Some(a) = base.audio_message.as_option_mut() {
        apply!(a);
        a.streaming_sidecar = upload.streaming_sidecar;
    } else if let Some(d) = base.document_message.as_option_mut() {
        apply!(d);
    } else {
        anyhow::bail!("unsupported upload");
    }
    Ok(())
}

pub(super) async fn prepare(
    client: &Client,
    m: &Outgoing,
    raw: &[u8],
    steps: &UnboundedSender<Step>,
) -> Result<wa::Message> {
    let mut message = wa::Message::decode_from_slice(raw)?;
    let key = MediaKey {
        row: m.row,
        chat: m.chat_jid.clone(),
        sender: ME.into(),
        id: m.msg_id.clone(),
    };
    let (reply, rx) = oneshot::channel();
    steps
        .send(Step::Read(key.clone(), reply))
        .map_err(|_| anyhow::anyhow!("session ended"))?;
    if let Some(bytes) = rx.await?? {
        let media_type = match classify(&message) {
            Content::Show(Kind::Image, _) => MediaType::Image,
            Content::Show(Kind::Video, _) => MediaType::Video,
            Content::Show(Kind::Document, _) => MediaType::Document,
            Content::Show(Kind::Sticker, _) => MediaType::Sticker,
            Content::Show(Kind::Voice, _) => MediaType::Ptt,
            _ => anyhow::bail!("unsupported upload"),
        };
        let uploaded = tokio::time::timeout(
            Duration::from_secs(120),
            client.upload(bytes, media_type, Default::default()),
        )
        .await??;
        fill(&mut message, uploaded)?;
        let (reply, rx) = oneshot::channel();
        steps
            .send(Step::Uploaded(key, message.encode_to_vec(), reply))
            .map_err(|_| anyhow::anyhow!("session ended"))?;
        rx.await??;
    }
    Ok(message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_metadata_round_trips_before_the_upload() {
        for (payload, expected) in [
            (Payload::Video, Kind::Video),
            (
                Payload::Voice {
                    seconds: 3,
                    waveform: vec![2, 5, 7],
                },
                Kind::Voice,
            ),
            (Payload::Sticker { animated: true }, Kind::Sticker),
            (Payload::Document("notes.pdf".into()), Kind::Document),
        ] {
            let (kind, body, message) = template(payload, 123, Some("caption".into()));
            assert_eq!(kind, expected);
            let raw = message.encode_to_vec();
            let recovered = wa::Message::decode_from_slice(&raw).unwrap();
            assert!(matches!(classify(&recovered),Content::Show(k,b) if k == kind && b == body));
            let meta = details(kind, body.as_deref(), Some(&raw));
            match kind {
                Kind::Voice => {
                    assert_eq!(meta.seconds, Some(3));
                    assert_eq!(meta.waveform, [2, 5, 7]);
                }
                Kind::Sticker => assert_eq!(
                    recovered.sticker_message.as_option().unwrap().is_animated,
                    Some(true)
                ),
                Kind::Document => {
                    assert_eq!(meta.filename.as_deref(), Some("notes.pdf"));
                    assert_eq!(meta.size, Some(123));
                }
                Kind::Video => assert_eq!(meta.size, Some(123)),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn late_upload_results_cannot_change_a_replacement_message() {
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        let file = Attachment {
            payload: Payload::Document("one.pdf".into()),
            bytes: vec![42],
        };
        db.write(|w| queue(w, "a", vec![file], None)).unwrap();
        let key = db.messages("a", None, 1).unwrap()[0].media_key();
        db.write(|w| {
            w.hide("a", ME, true, &key.id)?;
            w.queue_text("a", "new", "keep", 1, None)?;
            w.server_ack(&key.id, false)
        })
        .unwrap();
        assert!(db.write(|w| w.uploaded(&key, b"stale", 100)).is_err());
        let pending = db.write(|w| w.outbox_pending()).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].msg_id, "new");
    }

    #[test]
    fn album_is_queued_parent_first_and_children_share_its_id() {
        let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
        let photo = || Attachment {
            payload: Payload::Photo {
                width: 1,
                height: 1,
                thumbnail: vec![],
            },
            bytes: vec![42],
        };
        db.write(|w| queue(w, "a", vec![photo(), photo()], Some("hello".into())))
            .unwrap();
        let pending = db.write(|w| w.outbox_pending()).unwrap();
        let captioned =
            wa::Message::decode_from_slice(pending[1].media.as_deref().unwrap()).unwrap();
        assert!(matches!(classify(&captioned), Content::Show(Kind::Image, Some(t)) if t=="hello"));
        let rows = db.messages("a", None, 10).unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].kind, Kind::Album);
        assert_eq!(rows[1].body.as_deref(), Some("hello"));
        assert_eq!(rows[2].body, None);
        for row in &rows[1..] {
            assert_eq!(row.details.album.as_ref(), Some(&rows[0].msg_id));
        }
    }
}
