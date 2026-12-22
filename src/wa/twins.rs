//! A photo or video sent in HD comes as two messages: the standard one, and
//! a better copy that names it as its parent. They are shown as one, which
//! loads the better copy only when it is opened.
use super::*;
use waproto::protobuf::Message as _;

/// The message this one is another copy of, and whether it's the copy worth
/// showing: the others are in formats or sizes meant for newer phones.
pub fn twin_of(raw: &[u8]) -> Option<(String, bool)> {
    use wa::message_association::AssociationType as T;
    let message = wa::Message::decode_from_slice(raw).ok()?;
    let association = context(&message)?.message_association.as_option()?;
    let better = match association.association_type? {
        T::HdImageDualUpload | T::HdVideoDualUpload => true,
        T::HevcVideoDualUpload
        | T::Av1VideoDualUpload
        | T::StreamedHdVideoDualUpload
        | T::OriginalVideoDualUpload
        | T::OriginalImageDualUpload => false,
        _ => return None,
    };
    let parent = association.parent_message_key.as_option()?.id.clone()?;
    (!parent.is_empty()).then_some((parent, better))
}

/// The context beside the content, whichever wrapper carries it.
fn context(message: &wa::Message) -> Option<&wa::MessageContextInfo> {
    let sent = message
        .device_sent_message
        .as_option()
        .and_then(|d| d.message.as_option());
    [sent, Some(message), Some(message.get_base_message())]
        .into_iter()
        .flatten()
        .filter_map(|m| m.message_context_info.as_option())
        .find(|c| c.message_association.is_set())
        .or_else(|| message.message_context_info.as_option())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use wa::message_association::AssociationType as T;
    use waproto::protobuf::MessageField;

    type Row = (String, Option<String>, String, Option<String>);

    const CHAT: &str = "55-66@g.us";
    const ANN: &str = "123@s.whatsapp.net";
    const BOB: &str = "456@s.whatsapp.net";

    fn photo(url: &str, caption: Option<&str>, twin: Option<(T, &str)>) -> wa::Message {
        let mut image = wa::message::ImageMessage::default();
        image.url = Some(url.into());
        image.caption = caption.map(Into::into);
        let mut m = wa::Message::default();
        m.image_message = MessageField::some(image);
        let Some((kind, parent)) = twin else { return m };
        let mut key = wa::MessageKey::default();
        key.id = Some(parent.into());
        let mut m = wacore::proto_helpers::wrap_as_album_child(m, key);
        let context = m.message_context_info.as_option_mut().unwrap();
        let association = context.message_association.as_option_mut().unwrap();
        association.association_type = Some(kind);
        m
    }

    fn add(db: &mut Store, who: &str, id: &str, ts: i64, m: &wa::Message) -> bool {
        db.write(|w| apply_content(w, CHAT, who, false, id, ts, m, Status::Delivered, true))
            .unwrap()
            .is_some()
    }

    fn url(raw: Vec<u8>) -> String {
        let m = wa::Message::decode_from_slice(&raw).unwrap();
        let image = m.get_base_message().image_message.as_option().unwrap();
        image.url.clone().unwrap()
    }

    /// Each message: its id, caption, picture and HD picture.
    fn shown(db: &Store) -> Vec<Row> {
        db.conn
            .prepare("SELECT msg_id, body, raw, hd FROM messages ORDER BY ts, row")
            .unwrap()
            .query_map([], |r| {
                let hd: Option<Vec<u8>> = r.get(3)?;
                Ok((r.get(0)?, r.get(1)?, url(r.get(2)?), hd.map(url)))
            })
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn store() -> Store {
        Store::open(std::path::Path::new(":memory:")).unwrap()
    }

    fn one(hd: Option<&str>) -> Vec<Row> {
        let hd = hd.map(Into::into);
        vec![("sd".into(), Some("Look".into()), "sd".into(), hd)]
    }

    fn unread(db: &Store) -> i64 {
        db.conn
            .query_row("SELECT unread FROM chats", [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn an_hd_photo_is_one_message_in_either_order() {
        let sd = photo("sd", Some("Look"), None);
        let hd = photo("hd", None, Some((T::HdImageDualUpload, "sd")));
        let mut db = store();
        assert!(add(&mut db, ANN, "sd", 1, &sd));
        // No second notification, and nothing changes when it's seen again.
        for _ in 0..2 {
            assert!(!add(&mut db, ANN, "hd", 2, &hd));
            assert!(!add(&mut db, ANN, "sd", 1, &sd));
            assert_eq!(shown(&db), one(Some("hd")));
            assert_eq!(unread(&db), 1);
        }

        let mut db = store();
        assert!(add(&mut db, ANN, "hd", 2, &hd));
        assert_eq!(shown(&db).len(), 1);
        add(&mut db, ANN, "sd", 1, &sd);
        assert_eq!(shown(&db), one(Some("hd")));
        assert_eq!(unread(&db), 1);
    }

    #[test]
    fn other_copies_go_but_other_peoples_and_albums_stay() {
        let mut db = store();
        add(&mut db, ANN, "sd", 1, &photo("sd", Some("Look"), None));
        let original = photo("big", None, Some((T::OriginalImageDualUpload, "sd")));
        add(&mut db, ANN, "big", 2, &original);
        assert_eq!(shown(&db), one(None));
        // Someone else can't change Ann's photo.
        let fake = photo("fake", None, Some((T::HdImageDualUpload, "sd")));
        add(&mut db, BOB, "fake", 3, &fake);
        let album = photo("next", None, Some((T::MediaAlbum, "sd")));
        add(&mut db, ANN, "next", 4, &album);
        let urls: Vec<_> = shown(&db).into_iter().map(|m| m.2).collect();
        assert_eq!(urls, ["sd", "fake", "next"]);
    }

    #[test]
    fn an_hd_photo_in_an_album_stays_in_it() {
        let mut db = store();
        let sd = photo("sd", None, Some((T::MediaAlbum, "album")));
        add(&mut db, ANN, "sd", 1, &sd);
        let hd = photo("hd", None, Some((T::HdImageDualUpload, "sd")));
        add(&mut db, ANN, "hd", 2, &hd);
        let raw: Vec<u8> = db
            .conn
            .query_row("SELECT raw FROM messages", [], |r| r.get(0))
            .unwrap();
        let details = details(Kind::Image, None, Some(&raw));
        assert_eq!(details.album.as_deref(), Some("album"));
        assert_eq!(shown(&db)[0].3.as_deref(), Some("hd"));
        assert!(db.messages(CHAT, None, 5).unwrap()[0].details.hd);
    }

    #[test]
    fn pairs_saved_before_are_joined_with_their_reactions() {
        let mut db = store();
        let hd = photo("hd", None, Some((T::HdImageDualUpload, "sd")));
        for (id, m) in [("sd", photo("sd", Some("Look"), None)), ("hd", hd)] {
            db.conn
                .execute(
                    "INSERT INTO messages (chat_jid, sender_jid, msg_id, from_me, ts, kind, body, raw)
                     VALUES (?1, ?2, ?3, 0, 1, 'image', ?4, ?5)",
                    (CHAT, ANN, id, (id == "sd").then_some("Look"), m.encode_to_vec()),
                )
                .unwrap();
        }
        db.write(|w| w.react(CHAT, "hd", BOB, false, "😂", 5))
            .unwrap();
        db.write(|w| w.join_twins()).unwrap();
        assert_eq!(shown(&db), one(Some("hd")));
        let on: String = db
            .conn
            .query_row("SELECT msg_id FROM reactions", [], |r| r.get(0))
            .unwrap();
        assert_eq!(on, "sd");
    }

    #[test]
    fn the_hd_copy_loads_only_when_asked_and_goes_with_its_message() {
        use crate::store::MediaSource::{Cached, Original};
        let mut db = store();
        add(&mut db, ANN, "sd", 1, &photo("sd", Some("Look"), None));
        let hd = photo("hd", None, Some((T::HdImageDualUpload, "sd")));
        add(&mut db, ANN, "hd", 2, &hd);
        let key = db.messages(CHAT, None, 5).unwrap()[0].media_key();
        db.write(|w| {
            assert!(matches!(w.media_source(&key)?, Some(Original(r)) if url(r.clone()) == "sd"));
            w.cache_media(&key, b"small", 100)?;
            // Having the standard copy is not having the HD one.
            assert!(matches!(w.hd_source(&key)?, Some(Original(r)) if url(r.clone()) == "hd"));
            w.cache_hd(&key, b"large", 100)?;
            assert_eq!(w.hd_source(&key)?, Some(Cached(b"large".to_vec())));
            // A standard copy that arrives late doesn't replace it.
            w.cache_media(&key, b"small", 100)?;
            assert_eq!(w.hd_source(&key)?, Some(Cached(b"large".to_vec())));
            w.revoke(CHAT, ANN, false, "sd")?;
            assert_eq!(w.hd_source(&key)?, None);
            Ok(())
        })
        .unwrap();
        let left: i64 = db
            .conn
            .query_row(
                "SELECT COUNT(*) FROM messages WHERE hd IS NOT NULL",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "a deleted message keeps nothing");
    }
}
