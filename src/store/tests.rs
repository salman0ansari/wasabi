use super::*;

pub(super) fn store() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}

pub(super) fn msg(chat: &str, sender: &str, id: &str, ts: i64, body: &str) -> NewMessage {
    NewMessage {
        chat_jid: chat.into(),
        sender_jid: sender.into(),
        msg_id: id.into(),
        from_me: sender == ME,
        ts,
        kind: Kind::Text,
        body: Some(body.into()),
        status: Status::Sent,
        count_unread: true,
        raw: Some(b"raw".to_vec()),
        quote: None,
        forwarded: false,
    }
}

pub(super) const A: &str = "111@s.whatsapp.net";
pub(super) const A_LID: &str = "999@lid";
pub(super) const B: &str = "222@s.whatsapp.net";
const G: &str = "123-456@g.us";

#[test]
fn a_call_gets_one_line_and_sends_nothing_back() {
    let line = |id: &str, ts, body: &str| NewMessage {
        kind: Kind::Call,
        raw: None,
        ..msg(A, A, id, ts, body)
    };
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "m1", 500, "hi"))?;
        assert!(w.insert_message(&line("call:X", 1000, "Missed voice call"))?);
        // WhatsApp's own record of it, and a replay of ours.
        assert!(!w.insert_message(&line("3EB0", 1020, "Missed voice call"))?);
        assert!(!w.insert_message(&line("call:X", 1000, "Missed voice call"))?);
        // Another call soon after, and one the phone made later.
        assert!(w.insert_message(&line("call:Y", 1030, "Missed voice call"))?);
        assert!(w.insert_message(&line("3EB1", 9000, "Voice call · 0:40"))?);
        // Theirs first, then ours.
        assert!(!w.insert_message(&line("call:Z", 9010, "Voice call · 0:40"))?);
        Ok(())
    })
    .unwrap();
    // Calls count as unread, but get no receipt, and no chat action
    // names one as the newest message.
    assert_eq!(s.chats().unwrap()[0].unread, 4);
    let ids = s.write(|w| w.take_unread(A)).unwrap();
    assert!(
        ids.iter().all(|(_, id)| !id.starts_with("call:")),
        "{ids:?}"
    );
    let last = s.write(|w| w.last_message_target(A)).unwrap().unwrap();
    assert_eq!(last.msg_id, "3EB1");
    let chat = &s.chats().unwrap()[0];
    assert_eq!(chat.last_preview.as_deref(), Some("Voice call · 0:40"));
    assert_eq!(chat.last_status, None);
}

#[test]
fn a_status_is_found_behind_many_newer_ones() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(STATUS, A, "expired", 10, "gone"))?;
        w.insert_message(&msg(STATUS, A, "one", 101, "first"))?;
        w.insert_message(&msg(STATUS, A, "two", 102, "second"))?;
        w.react(STATUS, "two", ME, true, "👍", 102_000)?;
        for i in 0..1100 {
            w.insert_message(&msg(STATUS, B, &format!("b{i}"), 200 + i, "other"))?;
        }
        Ok(())
    })
    .unwrap();
    let ids = |who: &str| {
        let posts = s.status_posts(who, 100).unwrap();
        posts.into_iter().map(|m| m.msg_id).collect::<Vec<_>>()
    };
    assert_eq!(ids(A), ["one", "two"]);
    let posts = s.status_posts(A, 101).unwrap();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].reactions[0].emoji, "👍");
    assert!(s.status_posts(A, i64::MAX).unwrap().is_empty());
    let others = ids(B);
    assert_eq!(others.len(), 1100);
    assert_eq!((&*others[0], &*others[1099]), ("b0", "b1099"));
}

#[test]
fn stars_and_pins_apply_in_any_order_and_go_with_the_message() {
    let mut s = store();
    s.write(|w| {
        // The star syncs before the message arrives.
        w.set_starred(A, "1", true)?;
        w.insert_message(&msg(A, A, "1", 10, "first"))?;
        w.insert_message(&msg(B, ME, "2", 20, "second"))?;
        w.set_starred(B, "2", true)?;
        w.set_pin(A, "1", 100, Some(1000))?;
        // An older unpin doesn't undo a newer pin.
        w.set_pin(A, "1", 50, None)?;
        Ok(())
    })
    .unwrap();
    assert!(s.messages(A, None, 1).unwrap()[0].starred);
    // Pinned till 1000: long past by the wall clock.
    assert!(!s.messages(A, None, 1).unwrap()[0].pinned);
    let starred = s.starred(10).unwrap();
    assert_eq!(
        starred
            .iter()
            .map(|h| (h.chat_jid.as_str(), h.author.as_str()))
            .collect::<Vec<_>>(),
        [(B, "You"), (A, "+111")]
    );
    assert_eq!(starred[1].snippet, "first");
    let pin = s.pinned(A, 500).unwrap().unwrap();
    assert_eq!((pin.preview.as_str(), pin.ts), ("first", 10));
    // Pins run out.
    assert!(s.pinned(A, 1000).unwrap().is_none());

    s.write(|w| {
        w.set_starred(B, "2", false)?;
        w.hide(A, A, false, "1")
    })
    .unwrap();
    assert!(s.starred(10).unwrap().is_empty());
    assert!(s.pinned(A, 500).unwrap().is_none());
    // Deleting for me forgot the star too: it doesn't come back.
    s.write(|w| w.insert_message(&msg(A, A, "3", 30, "third")))
        .unwrap();
    assert!(!s.messages(A, None, 1).unwrap()[0].starred);
}

#[test]
fn an_unpin_survives_replayed_and_out_of_order_events() {
    let mut s = store();
    s.write(|w| {
        w.set_pin(A, "id", 20, None)?;
        w.set_pin(A, "id", 10, Some(100))?;
        w.insert_message(&msg(A, A, "id", 1, "text"))?;
        w.set_pin(A, "id", 20, Some(100))
    })
    .unwrap();
    assert!(s.pinned(A, 50).unwrap().is_none());
    s.write(|w| w.set_pin(A, "id", 30, Some(100))).unwrap();
    assert!(s.pinned(A, 50).unwrap().is_some());
    s.write(|w| w.set_pin(A, "id", 30, None)).unwrap();
    assert!(s.pinned(A, 50).unwrap().is_none());
}

#[test]
fn a_partial_clear_preserves_annotations_that_arrived_before_a_newer_message() {
    let mut s = store();
    s.write(|w| {
        w.set_starred(A, "late", true)?;
        w.set_pin(A, "late", 40, Some(100))?;
        w.clear_chat(A, 20, false)?;
        w.insert_message(&msg(A, A, "late", 30, "after"))
    })
    .unwrap();
    assert_eq!(s.starred(5).unwrap().len(), 1);
    assert_eq!(s.pinned(A, 50).unwrap().unwrap().ts, 30);
}

#[test]
fn cleared_chats_stay_cleared_and_deleted_ones_leave_the_list() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "old"))?;
        w.insert_message(&msg(A, A, "2", 2, "old too"))?;
        w.react(A, "1", B, false, "👍", 1000)?;
        w.set_starred(A, "1", true)?;
        w.set_pin(A, "1", 1, Some(100))?;
        w.set_pin(A, "3", 2, Some(100))?;
        w.insert_message(&msg(A, A, "3", 5, "newer than the clear"))?;
        w.set_favorites(&[A.to_owned()])?;
        w.clear_chat(A, 2, false)
    })
    .unwrap();
    let bodies = |s: &Store| {
        s.messages(A, None, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.body.unwrap_or_default())
            .collect::<Vec<_>>()
    };
    assert_eq!(bodies(&s), ["newer than the clear"]);
    assert_eq!(s.pinned(A, 10).unwrap().unwrap().ts, 5);
    assert_eq!(
        s.conn
            .one("SELECT COUNT(*) FROM pins", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert_eq!(
        s.conn
            .one("SELECT COUNT(*) FROM stars", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    let chat = &s.chats().unwrap()[0];
    assert_eq!((chat.unread, chat.favorite), (1, true));
    // History arriving later can't bring the cleared ones back.
    assert!(
        !s.write(|w| w.insert_message(&msg(A, A, "1", 1, "old")))
            .unwrap()
    );
    assert_eq!(bodies(&s).len(), 1);

    // Deleting everything takes the chat out of the list…
    s.write(|w| w.clear_chat(A, 5, true)).unwrap();
    assert!(bodies(&s).is_empty());
    assert!(s.chats().unwrap().is_empty());
    // …until someone writes again.
    s.write(|w| w.insert_message(&msg(A, A, "4", 6, "hello again")))
        .unwrap();
    let chat = &s.chats().unwrap()[0];
    assert_eq!(
        (chat.jid.as_str(), chat.unread, chat.favorite),
        (A, 1, false)
    );
}

#[test]
fn favourites_keep_whatsapps_ids_and_follow_aliases() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "hi"))?;
        w.insert_message(&msg(B, B, "2", 2, "hi"))?;
        w.add_alias(A_LID, A)?;
        // As the phone sent it: A by its linked id.
        w.set_favorites(&[A_LID.to_owned(), G.to_owned()])
    })
    .unwrap();
    let favorite = |s: &Store| {
        s.chats()
            .unwrap()
            .into_iter()
            .filter(|c| c.favorite)
            .map(|c| c.jid)
            .collect::<Vec<_>>()
    };
    assert_eq!(favorite(&s), [A]);
    // Adding B keeps the others as they were, in order.
    let list = s.write(|w| w.favorites_with(B, true)).unwrap();
    assert_eq!(list, [A_LID, G, B]);
    s.write(|w| w.set_favorites(&list)).unwrap();
    assert_eq!(favorite(&s), [B, A]);
    // Taking A out finds it under its other id.
    let list = s.write(|w| w.favorites_with(A, false)).unwrap();
    assert_eq!(list, [G, B]);
    s.write(|w| w.set_favorites(&list)).unwrap();
    assert_eq!(favorite(&s), [B]);
    s.write(|w| w.set_favorites(&[])).unwrap();
    assert!(favorite(&s).is_empty());
}

#[test]
fn status_and_channels_stay_out_of_the_inbox() {
    let mut s = store();
    let channel = "120363000000000000@newsletter";
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "hello there"))?;
        w.insert_message(&msg(STATUS, B, "2", 2, "hello status"))?;
        w.insert_message(&msg(channel, channel, "3", 3, "hello channel"))?;
        Ok(())
    })
    .unwrap();
    let chats = s.chats().unwrap();
    assert_eq!(
        chats.iter().map(|c| c.jid.as_str()).collect::<Vec<_>>(),
        [A]
    );
    assert_eq!(s.channels().unwrap()[0].jid, channel);
    let posters = s.status_posters(0).unwrap();
    assert_eq!(
        (posters[0].jid.as_str(), posters[0].count, posters[0].unseen),
        (B, 1, 1)
    );
    assert_eq!(s.write(|w| w.status_seen(B, 2)).unwrap(), ["2"]);
    assert!(s.write(|w| w.status_seen(B, 2)).unwrap().is_empty());
    assert_eq!(s.status_posters(0).unwrap()[0].unseen, 0);
    assert!(s.status_posters(2).unwrap().is_empty());
    // Kept for the Updates page, and searchable only from there.
    assert_eq!(s.search("hello", None, None, 10).unwrap().len(), 1);
    assert_eq!(s.search("hello", Some(channel), None, 10).unwrap().len(), 1);
}

fn photo(s: &mut Store, id: &str) -> MediaKey {
    let mut m = msg(A, A, id, 1, "caption");
    m.kind = Kind::Image;
    s.write(|w| w.insert_message(&m)).unwrap();
    s.messages(A, None, 1).unwrap()[0].media_key()
}

#[test]
fn queued_files_survive_eviction_and_retries_reuse_the_upload() {
    let mut db = store();
    let mut m = msg(A, ME, "upload", 1, "photo");
    m.kind = Kind::Image;
    m.status = Status::Queued;
    db.write(|w| w.queue_media(&m, b"photo")).unwrap();
    let key = db.messages(A, None, 1).unwrap()[0].media_key();
    db.write(|w| {
        w.trim_media(0)?;
        assert_eq!(w.upload_bytes(&key)?.as_deref(), Some(b"photo".as_slice()));
        assert!(!w.queue_forward(B, "f", key.row, 2)?);
        w.uploaded(&key, b"uploaded", 100)?;
        assert!(w.upload_bytes(&key)?.is_none());
        assert!(matches!(
            w.media_source(&key)?,
            Some(MediaSource::Cached(_))
        ));
        w.finish(key.row, Status::Failed)?;
        assert!(w.requeue(key.row)?);
        let sent = w.outbox_pending()?;
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].msg_id, "upload");
        assert_eq!(sent[0].media.as_deref(), Some(b"uploaded".as_slice()));
        Ok(())
    })
    .unwrap();
    assert_eq!(db.media_bytes().unwrap(), 5);
}

#[test]
fn media_usage_survives_migration_replacement_rollback_and_deletion() {
    let mut s = Store::open(Path::new(":memory:")).unwrap();
    let a = photo(&mut s, "a");
    let b = photo(&mut s, "b");
    s.write(|w| w.cache_media(&a, b"abc", 20)).unwrap();
    // Upgrade an existing populated cache.
    super::migration_tests::rewind(&s.conn, 30);
    s.migrate().unwrap();
    assert_eq!(s.media_bytes().unwrap(), 3);
    s.write(|w| {
        w.cache_hd(&a, b"bigger", 20)?;
        w.cache_media(&a, b"late", 20)?;
        w.cache_media(&b, b"two", 20)?;
        w.media_source(&a)?;
        Ok(())
    })
    .unwrap();
    assert_eq!(s.media_bytes().unwrap(), 9);
    let rollback: Result<()> = s.write(|w| {
        w.trim_media(0)?;
        anyhow::bail!("roll back");
    });
    assert!(rollback.is_err());
    assert_eq!(s.media_bytes().unwrap(), 9);
    s.write(|w| w.hide(A, A, false, "b")).unwrap();
    assert_eq!(s.media_bytes().unwrap(), 6);
    s.write(|w| w.revoke(A, A, false, "a")).unwrap();
    assert_eq!(s.media_bytes().unwrap(), 0);
}

#[test]
fn media_cache_evicts_by_bytes_and_last_use() {
    let mut s = store();
    let a = photo(&mut s, "1");
    let b = photo(&mut s, "2");
    let c = photo(&mut s, "3");
    s.write(|w| {
        w.cache_media(&a, b"aa", 5)?;
        w.cache_media(&b, b"bbb", 5)?;
        assert_eq!(
            w.media_source(&a)?,
            Some(MediaSource::Cached(b"aa".to_vec()))
        );
        w.cache_media(&c, b"cccccc", 5)?;
        assert!(matches!(
            w.media_source(&c)?,
            Some(MediaSource::Original(_))
        ));
        w.cache_media(&c, b"ccc", 5)?;
        assert!(matches!(
            w.media_source(&b)?,
            Some(MediaSource::Original(_))
        ));
        assert!(matches!(w.media_source(&a)?, Some(MediaSource::Cached(_))));
        w.trim_media(2)?;
        assert!(matches!(
            w.media_source(&c)?,
            Some(MediaSource::Original(_))
        ));
        w.trim_media(0)?;
        assert!(w.cache_media(&a, b"aa", 0)?);
        assert!(matches!(
            w.media_source(&a)?,
            Some(MediaSource::Original(_))
        ));
        Ok(())
    })
    .unwrap();
}

#[test]
fn deleting_media_also_forgets_downloads_and_rejects_late_results() {
    let mut s = store();
    let a = photo(&mut s, "1");
    let b = photo(&mut s, "2");
    s.write(|w| {
        w.cache_media(&a, b"aa", 10)?;
        w.cache_media(&b, b"bb", 10)?;
        w.revoke(A, A, false, "1")?;
        w.hide(A, A, false, "2")?;
        assert!(!w.cache_media(&a, b"late", 10)?);
        assert_eq!(w.media_source(&a)?, None);
        Ok(())
    })
    .unwrap();
    let c = photo(&mut s, "3");
    assert_eq!(b.row, c.row);
    assert!(!s.write(|w| w.cache_media(&b, b"late", 10)).unwrap());
    assert_eq!(
        s.conn
            .query_row("SELECT COUNT(*) FROM media_cache", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn private_messages_cannot_be_restored_by_edits_or_replays() {
    let mut db = store();
    let old = photo(&mut db, "old");
    db.write(|w| {
        w.cache_media(&old, b"preview", 10)?;
        for id in ["old", "new"] {
            let mut private = msg(A, A, id, 2, "secret");
            private.kind = Kind::ViewOnce;
            w.insert_message(&private)?;
            w.edit(A, A, false, id, "edited secret", 1)?;
            w.insert_message(&msg(A, A, id, 2, "duplicate"))?;
        }
        Ok(())
    })
    .unwrap();
    for m in db.messages(A, None, 10).unwrap() {
        assert_eq!(m.kind, Kind::ViewOnce);
        assert!(!m.has_original && !m.edited && m.body.is_none());
        assert!(!db.write(|w| w.queue_forward(B, "copy", m.row, 3)).unwrap());
    }
    assert_eq!(
        db.conn
            .query_row("SELECT count(*) FROM media_cache", [], |r| r
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
}

#[test]
fn missing_originals_and_view_once_are_never_cacheable() {
    let mut s = store();
    for (id, kind) in [("old", Kind::Image), ("once", Kind::ViewOnce)] {
        let mut m = msg(A, A, id, 1, "");
        m.kind = kind;
        if kind == Kind::Image {
            m.raw = None;
        }
        s.write(|w| w.insert_message(&m)).unwrap();
        let key = s.messages(A, None, 1).unwrap()[0].media_key();
        assert_eq!(s.write(|w| w.media_source(&key)).unwrap(), None);
        assert!(!s.write(|w| w.cache_media(&key, b"data", 10)).unwrap());
    }
}

#[test]
fn duplicate_messages_are_stored_once() {
    let mut s = store();
    s.write(|w| {
        assert!(w.insert_message(&msg(A, A, "1", 10, "hi"))?);
        assert!(!w.insert_message(&msg(A, A, "1", 10, "hi"))?);
        Ok(())
    })
    .unwrap();
    assert_eq!(s.messages(A, None, 50).unwrap().len(), 1);
    assert_eq!(s.chats().unwrap()[0].unread, 1);
}

#[test]
fn revoke_before_message_never_shows_content() {
    let mut s = store();
    s.write(|w| {
        for id in ["before", "after"] {
            let mut m = msg(A, A, id, 10, "secret");
            m.quote = Some(NewQuote {
                msg_id: "q".into(),
                sender: Some(A.into()),
                preview: "private".into(),
                chat: None,
            });
            if id == "before" {
                w.revoke(A, A, false, id)?;
                assert!(!w.insert_message(&m)?);
            } else {
                assert!(w.insert_message(&m)?);
                w.revoke(A, A, false, id)?;
            }
        }
        Ok(())
    })
    .unwrap();
    let messages = s.messages(A, None, 50).unwrap();
    assert_eq!(messages.len(), 2);
    for m in messages {
        assert_eq!(m.kind, Kind::Deleted);
        assert!(m.body.is_none() && m.quote.is_none() && !m.has_original);
    }
}

#[test]
fn revoke_drops_the_original_data() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 10, "secret"))?;
        w.revoke(A, A, false, "1")
    })
    .unwrap();
    let raw: Option<Vec<u8>> = s
        .conn
        .query_row("SELECT raw FROM messages", [], |r| r.get(0))
        .unwrap();
    assert_eq!(raw, None);
}

#[test]
fn a_second_copy_upgrades_an_unsupported_message() {
    let mut s = store();
    s.write(|w| {
        let mut first = msg(A, A, "1", 10, "");
        first.kind = Kind::Unsupported;
        first.body = None;
        first.raw = None;
        w.insert_message(&first)?;
        w.insert_message(&msg(A, A, "1", 10, "now readable"))
    })
    .unwrap();
    let m = &s.messages(A, None, 50).unwrap()[0];
    assert_eq!(
        (m.kind, m.body.as_deref()),
        (Kind::Text, Some("now readable"))
    );
}

#[test]
fn delete_for_me_takes_plugin_notes_too() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 10, "secret"))?;
        w.plugin_shown(
            A,
            A,
            "1",
            "Keep",
            &crate::plugins::Shown::Note("secret".into()),
        )?;
        w.hide(A, A, false, "1")
    })
    .unwrap();
    let left: i64 = s
        .conn
        .query_row("SELECT COUNT(*) FROM plugin_shown", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn revoke_only_hits_the_exact_sender() {
    let mut s = store();
    let group = "123@g.us";
    s.write(|w| {
        w.insert_message(&msg(group, "a@s.whatsapp.net", "X", 1, "from a"))?;
        w.insert_message(&msg(group, "b@s.whatsapp.net", "X", 2, "from b"))?;
        w.revoke(group, "a@s.whatsapp.net", false, "X")
    })
    .unwrap();
    let ms = s.messages(group, None, 50).unwrap();
    assert_eq!(ms[0].kind, Kind::Deleted);
    assert_eq!(ms[1].body.as_deref(), Some("from b"));
}

#[test]
fn edit_after_revoke_stays_deleted() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 10, "v1"))?;
        w.revoke(A, A, false, "1")?;
        w.edit(A, A, false, "1", "v2", 1)
    })
    .unwrap();
    assert_eq!(s.messages(A, None, 50).unwrap()[0].kind, Kind::Deleted);
}

#[test]
fn replaying_a_send_never_requeues_or_rewrites_an_old_message() {
    let mut db = store();
    db.write(|w| {
        w.queue_text(A, "one", "original", 10, None)?;
        w.queue_text(A, "one", "again", 10, None)?;
        let pending = w.outbox_pending()?;
        assert_eq!(pending.len(), 1);
        assert!(w.server_ack("one", true)?);
        w.queue_response(B, "one", "reply", 12, pending[0].row, b"new")?;
        w.queue_composed(A, "one", Kind::Contact, "name", 13, b"new")?;
        assert!(!w.queue_forward(B, "one", pending[0].row, 14)?);
        w.revoke(B, ME, true, "gone")?;
        w.queue_text(B, "gone", "already deleted", 15, None)?;
        assert!(w.outbox_pending()?.is_empty());
        Ok(())
    })
    .unwrap();
    let m = &db.messages(A, None, 10).unwrap()[0];
    assert_eq!(m.kind, Kind::Text);
    assert_eq!(m.body.as_deref(), Some("original"));
    assert!(!m.has_original);
}

#[test]
fn outbox_sends_once_and_never_resends_after_a_crash() {
    let mut s = store();
    s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
    s.write(|w| w.queue_text(A, "X2", "there", 11, None))
        .unwrap();
    let pending = s.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(pending.len(), 2);
    assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Queued);

    // X1 is acked; X2 was handed over, then the app crashed.
    s.write(|w| w.mark_attempted(pending[0].row)).unwrap();
    s.write(|w| w.mark_attempted(pending[1].row)).unwrap();
    s.write(|w| w.server_ack("X1", true)).unwrap();
    s.write(|w| w.recover_outbox()).unwrap();

    assert!(s.write(|w| w.outbox_pending()).unwrap().is_empty());
    let m = s.messages(A, None, 10).unwrap();
    assert_eq!(m[0].status, Status::Sent);
    assert_eq!(m[1].status, Status::Unknown);
}

#[test]
fn answers_to_business_messages_go_out_once_and_keep_their_form() {
    let mut s = store();
    s.write(|w| w.queue_text(A, "Q", "pick one", 10, None))
        .unwrap();
    let question = s.messages(A, None, 10).unwrap()[0].row;
    s.write(|w| w.queue_response(A, "R", "Yes", 11, question, b"encoded"))
        .unwrap();
    let pending = s.write(|w| w.outbox_pending()).unwrap();
    let answer = pending.iter().find(|m| m.msg_id == "R").unwrap();
    assert_eq!(answer.body, "Yes");
    assert_eq!(answer.response.as_deref(), Some(&b"encoded"[..]));
    assert_eq!(answer.quote.as_ref().unwrap().msg_id, "Q");
    assert!(answer.media.is_none());

    s.write(|w| w.mark_attempted(answer.row)).unwrap();
    s.write(|w| w.recover_outbox()).unwrap();
    let again = s.write(|w| w.outbox_pending()).unwrap();
    assert!(again.iter().all(|m| m.msg_id != "R"));
}

#[test]
fn only_failed_or_unknown_messages_can_be_retried() {
    let mut s = store();
    s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
    let row = s.messages(A, None, 10).unwrap()[0].row;
    // Still queued: nothing to retry.
    assert!(!s.write(|w| w.requeue(row)).unwrap());
    s.write(|w| w.server_ack("X1", false)).unwrap();
    assert!(s.write(|w| w.requeue(row)).unwrap());
    let pending = s.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].msg_id, "X1");
    assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Queued);
    // Sent messages can't be retried.
    s.write(|w| w.server_ack("X1", true)).unwrap();
    assert!(!s.write(|w| w.requeue(row)).unwrap());
}

#[test]
fn opening_a_chat_takes_only_its_unread_messages() {
    let mut s = store();
    let b = "222@s.whatsapp.net";
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "old"))?;
        w.insert_message(&msg(A, ME, "2", 2, "mine"))?;
        w.insert_message(&msg(A, A, "3", 3, "new"))?;
        w.insert_message(&msg(A, A, "4", 4, "newer"))?;
        w.set_read(A, true)?;
        w.set_read(A, false)?; // marked unread: count becomes 1
        w.insert_message(&msg(b, b, "9", 5, "other chat"))
    })
    .unwrap();
    let taken = s.write(|w| w.take_unread(A)).unwrap();
    assert_eq!(taken, vec![(A.to_owned(), "4".to_owned())]);
    assert!(s.write(|w| w.take_unread(A)).unwrap().is_empty());
    let chats = s.chats().unwrap();
    assert_eq!(chats.iter().find(|c| c.jid == A).unwrap().unread, 0);
    assert_eq!(chats.iter().find(|c| c.jid == b).unwrap().unread, 1);
}

#[test]
fn polls_count_the_latest_vote_of_each_voter() {
    let mut s = store();
    s.write(|w| {
        let mut poll = msg(G, A, "P1", 1, "Lunch?");
        poll.kind = Kind::Poll;
        w.insert_message(&poll)?;
        w.set_poll_options(G, "P1", &["Pizza".into(), "Sushi".into()], 0)?;
        w.poll_vote(G, "P1", A, 10, &[0])?;
        w.poll_vote(G, "P1", B, 10, &[0, 1])?;
        w.poll_vote(G, "P1", ME, 10, &[1])?;
        // A changes their mind; an older vote arriving late changes nothing.
        w.poll_vote(G, "P1", A, 20, &[1])?;
        w.poll_vote(G, "P1", A, 15, &[0])?;
        // B takes their vote back.
        w.poll_vote(G, "P1", B, 30, &[])
    })
    .unwrap();
    let poll = s.messages(G, None, 10).unwrap()[0].poll.clone().unwrap();
    let counts: Vec<(u32, bool)> = poll.options.iter().map(|o| (o.votes, o.mine)).collect();
    assert_eq!(counts, [(0, false), (2, true)]);
    assert_eq!(poll.voters, 2);
    assert!(poll.multiple);
}

#[test]
fn votes_wait_for_their_poll() {
    let mut s = store();
    let vote = PendingVote {
        chat_jid: G.into(),
        poll_id: "P2".into(),
        voter: A.into(),
        ts_ms: 5,
        payload: vec![1],
        iv: vec![2],
    };
    s.write(|w| w.pend_poll_vote(&vote)).unwrap();
    assert!(s.write(|w| w.take_poll_votes()).unwrap().is_empty());
    s.write(|w| {
        let mut poll = msg(G, B, "P2", 1, "Where?");
        poll.kind = Kind::Poll;
        w.insert_message(&poll)
    })
    .unwrap();
    let taken = s.write(|w| w.take_poll_votes()).unwrap();
    assert_eq!(taken.len(), 1);
    assert_eq!(taken[0].0, vote);
    assert_eq!(taken[0].1.creator, B);
    // Taken once only.
    assert!(s.write(|w| w.take_poll_votes()).unwrap().is_empty());
    assert_eq!(s.write(|w| w.polls_without_options()).unwrap().len(), 1);
}

#[test]
fn new_chat_search_only_offers_saved_people_without_a_chat() {
    let mut s = store();
    s.write(|w| {
        w.set_contact(A, Some("Éva"), None)?;
        w.set_contact(B, None, Some("Éva"))?;
        Ok(())
    })
    .unwrap();
    assert_eq!(s.new_contacts("éVA", 10).unwrap().len(), 1);
    assert_eq!(s.new_contacts("111", 10).unwrap()[0].jid, A);
    s.write(|w| w.insert_message(&msg(A, A, "m", 1, "hey")))
        .unwrap();
    assert!(s.new_contacts("éva", 10).unwrap().is_empty());
}

#[test]
fn shared_items_exclude_private_and_hidden_content_and_skip_invalid_links() {
    let mut s = store();
    s.write(|w| {
        for (id, kind) in [
            ("photo", Kind::Image),
            ("doc", Kind::Document),
            ("once", Kind::ViewOnce),
            ("hidden", Kind::Image),
            ("missing", Kind::Video),
            ("gone", Kind::Deleted),
        ] {
            let mut item = msg(A, A, id, 1, "");
            item.kind = kind;
            if id == "missing" {
                item.raw = None;
            }
            w.insert_message(&item)?;
        }
        w.plugin_shown(A, A, "hidden", "Filter", &crate::plugins::Shown::Hide)?;
        w.insert_message(&msg(A, A, "link", 2, "see https://example.org"))?;
        for n in 0..10 {
            w.insert_message(&msg(A, A, &format!("invalid-{n}"), 3, "http is a protocol"))?;
        }
        Ok(())
    })
    .unwrap();
    let ids = |n| {
        s.shared(A, None, n)
            .unwrap()
            .into_iter()
            .map(|m| m.msg_id)
            .collect::<Vec<_>>()
    };
    assert_eq!(ids(2), ["link", "doc"]);
    assert_eq!(ids(20), ["link", "doc", "photo"]);
    let page = s.shared(A, None, 2).unwrap();
    let next = s.shared(A, Some((page[1].ts, page[1].row)), 2).unwrap();
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].msg_id, "photo");
}

#[test]
fn plugins_mark_messages_without_changing_them() {
    use crate::plugins::Shown;
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "M1", 1, "buy now!!"))?;
        w.insert_message(&msg(A, A, "M2", 2, "hola"))?;
        w.plugin_shown(A, A, "M1", "Spam", &Shown::Hide)?;
        w.plugin_shown(A, A, "M2", "Translate", &Shown::Note("hello".into()))?;
        w.plugin_shown(A, A, "M2", "Upper", &Shown::Replace("HOLA".into()))
    })
    .unwrap();
    let page = s.messages(A, None, 10).unwrap();
    assert_eq!(page[0].body.as_deref(), Some("buy now!!"));
    assert_eq!(
        page[0].plugin.as_ref().unwrap().hidden_by.as_deref(),
        Some("Spam")
    );
    let view = page[1].plugin.clone().unwrap();
    assert_eq!(view.notes, [("hello".to_owned(), "Translate".to_owned())]);
    assert_eq!(view.replaced, Some(("HOLA".to_owned(), "Upper".to_owned())));
    assert_eq!(page[1].body.as_deref(), Some("hola"));
}

#[test]
fn group_ticks_wait_for_every_member() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(G, ME, "M1", 1, "hello all"))?;
        w.set_members(G, &[(A.into(), false), (B.into(), false)])
    })
    .unwrap();
    let status = |s: &Store| s.messages(G, None, 5).unwrap()[0].status;
    let ids = ["M1".to_owned()];
    s.write(|w| w.member_receipt(G, &ids, A, Status::Read, 10))
        .unwrap();
    assert_eq!(status(&s), Status::Sent);
    s.write(|w| w.member_receipt(G, &ids, B, Status::Delivered, 11))
        .unwrap();
    assert_eq!(status(&s), Status::Delivered);
    s.write(|w| w.member_receipt(G, &ids, B, Status::Read, 12))
        .unwrap();
    assert_eq!(status(&s), Status::Read);
    // Receipts for messages that aren't ours are ignored.
    s.write(|w| w.member_receipt(G, &["X".to_owned()], A, Status::Read, 13))
        .unwrap();
    let row = s.messages(G, None, 5).unwrap()[0].row;
    let receipts = s.receipts(row).unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(receipts[0].read, Some(12));
    assert!(receipts.iter().all(|r| r.delivered.is_some()));
}

#[test]
fn receipts_wait_for_their_message() {
    let mut s = store();
    let ids = ["M1".to_owned()];
    s.write(|w| {
        w.set_meta("own_pn", "99999999@s.whatsapp.net")?;
        w.set_members(G, &[(A.into(), false), (B.into(), false)])?;
        w.member_receipt(G, &ids, A, Status::Read, 10)?;
        w.member_receipt(G, &ids, B, Status::Delivered, 11)?;
        // Another device of ours is not a reader.
        w.member_receipt(G, &ids, "99999999@s.whatsapp.net", Status::Delivered, 9)?;
        w.insert_message(&msg(G, ME, "M1", 1, "sent from the phone"))?;
        w.peer_receipt(A, &ids, Status::Read, 12)?;
        w.insert_message(&msg(A, ME, "M1", 1, "sent from the phone"))
    })
    .unwrap();
    let group = &s.messages(G, None, 5).unwrap()[0];
    assert_eq!(group.status, Status::Delivered);
    let receipts = s.receipts(group.row).unwrap();
    assert_eq!(
        receipts.iter().map(|r| r.read).collect::<Vec<_>>(),
        [Some(10), None]
    );
    assert_eq!(s.messages(A, None, 5).unwrap()[0].status, Status::Read);
    // Nor when an earlier version stored it.
    s.conn
        .execute(
            "INSERT INTO receipts (chat_jid, msg_id, member, delivered)
             VALUES (?1, 'M1', '99999999@s.whatsapp.net', 9)",
            [G],
        )
        .unwrap();
    assert_eq!(s.receipts(group.row).unwrap().len(), 2);
    // A message of someone else's never gets readers.
    s.write(|w| {
        w.insert_message(&msg(G, A, "M2", 2, "theirs"))?;
        w.member_receipt(G, &["M2".to_owned()], B, Status::Read, 13)
    })
    .unwrap();
    let left: i64 = s
        .conn
        .query_row(
            "SELECT COUNT(*) FROM receipts WHERE msg_id = 'M2'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(left, 0);
}

#[test]
fn one_person_under_two_addresses_is_one_reader() {
    let mut s = store();
    let ids = ["M1".to_owned()];
    s.write(|w| {
        w.set_members(G, &[(A.into(), false), (B.into(), false)])?;
        w.insert_message(&msg(G, ME, "M1", 1, "hello"))?;
        w.member_receipt(G, &ids, "777@lid", Status::Delivered, 5)?;
        w.add_alias("777@lid", A)?;
        w.member_receipt(G, &ids, A, Status::Read, 6)
    })
    .unwrap();
    let m = &s.messages(G, None, 5).unwrap()[0];
    assert_eq!(m.status, Status::Sent, "the other member hasn't got it");
    let receipts = s.receipts(m.row).unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(
        (receipts[0].delivered, receipts[0].read),
        (Some(5), Some(6))
    );
}

#[test]
fn group_info_lists_admins_first_and_names_us() {
    let mut s = store();
    let g = "1203630002@g.us";
    assert_eq!(s.group_info(g).unwrap(), None);
    s.write(|w| {
        w.set_meta("own_pn", "99999999@s.whatsapp.net")?;
        w.set_contact("11111111@s.whatsapp.net", Some("Zed"), None)?;
        w.set_contact("22222222@s.whatsapp.net", Some("Asha"), None)?;
        w.set_group(
            g,
            &GroupFacts {
                subject: Some("Trip".into()),
                members: vec![
                    ("22222222@s.whatsapp.net".into(), false),
                    ("99999999@s.whatsapp.net".into(), false),
                    ("11111111@s.whatsapp.net".into(), true),
                ],
                description: Some("weekend plans".into()),
                created: Some(1_700_000_000),
                creator: Some("11111111@s.whatsapp.net".into()),
                settings: None,
            },
        )
    })
    .unwrap();
    let info = s.group_info(g).unwrap().unwrap();
    let names: Vec<&str> = info.members.iter().map(|m| m.name.as_str()).collect();
    assert_eq!(names, ["Zed", "You", "Asha"]);
    // The group's name comes along, and joining puts it in the list.
    assert!(s.chats().unwrap().iter().all(|c| c.jid != g));
    s.write(|w| w.joined(g, 1_800_000_000)).unwrap();
    assert!(
        s.chats()
            .unwrap()
            .iter()
            .any(|c| c.jid == g && c.name == "Trip")
    );
    assert!(info.members[0].admin && info.members[1].me);
    assert_eq!(info.creator.as_deref(), Some("Zed"));
    assert_eq!(info.description.as_deref(), Some("weekend plans"));
}

#[test]
fn sends_carry_the_members_they_mention() {
    let mut s = store();
    let g = "1203630001@g.us";
    s.write(|w| {
        w.set_members(
            g,
            &[
                ("11111111@lid".into(), false),
                ("22222222@lid".into(), true),
            ],
        )?;
        w.set_contact("11111111@lid", Some("Asha"), None)?;
        w.queue_text(
            g,
            "M1",
            "hi @11111111 and @33333333, mail a@22222222",
            5,
            None,
        )
    })
    .unwrap();
    let out = s.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(out[0].mentions, ["11111111@lid"]);
    let names: Vec<String> = s.members(g).unwrap().into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["22222222", "Asha"]);
    assert_eq!(
        mentioned_users("@12345 x@67890 (@11111"),
        ["12345", "11111"]
    );
    assert_ne!(s.own_group_role(g).unwrap(), Some(true));
    s.write(|w| w.set_meta("own_lid", "22222222:3@lid"))
        .unwrap();
    assert_eq!(s.own_group_role(g).unwrap(), Some(true));
}

#[test]
fn mentions_show_names_when_known() {
    let names = |u: &str| (u == "12345678").then(|| "Asha".to_owned());
    assert_eq!(replace_mentions("hi @12345678!", names), "hi @Asha!");
    assert_eq!(
        replace_mentions("@12345678 and @99999999", names),
        "@Asha and @99999999"
    );
    assert_eq!(
        replace_mentions("mail a@12345678", names),
        "mail a@12345678"
    );
    assert_eq!(
        replace_mentions("@ 12345678 @1234", names),
        "@ 12345678 @1234"
    );
    assert_eq!(replace_mentions("नमस्ते @12345678", names), "नमस्ते @Asha");
}

#[test]
fn mentions_resolve_through_aliases() {
    let mut s = store();
    s.write(|w| {
        w.add_alias("123456789@lid", A)?;
        w.set_contact(A, Some("Asha"), None)?;
        w.insert_message(&msg("g@g.us", A, "1", 1, "hey @123456789 look"))
    })
    .unwrap();
    let m = s.messages("g@g.us", None, 10).unwrap();
    assert_eq!(m[0].body.as_deref(), Some("hey @Asha look"));
    let preview = s.chats().unwrap()[0].last_preview.clone();
    assert_eq!(preview.as_deref(), Some("hey @Asha look"));
}

#[test]
fn muted_chats_give_no_notice() {
    let mut s = store();
    let g = "g@g.us";
    s.write(|w| {
        w.set_contact(A, Some("Asha"), None)?;
        w.upsert_chat(g, Some("Family"), None, None, None)?;
        w.insert_message(&msg(g, A, "1", 1, "hi"))
    })
    .unwrap();
    let n = s.notice(g, A, Kind::Text, Some("hi")).unwrap().unwrap();
    assert_eq!(n.chat_name, "Family");
    assert_eq!(n.sender_name.as_deref(), Some("Asha"));
    assert_eq!(n.text, "hi");

    s.write(|w| w.set_muted(g, -1)).unwrap();
    assert_eq!(s.notice(g, A, Kind::Text, Some("hi")).unwrap(), None);
    // A mute that has ended doesn't count.
    s.write(|w| w.set_muted(g, 1_000)).unwrap();
    assert!(s.notice(g, A, Kind::Text, Some("hi")).unwrap().is_some());
}

#[test]
fn replies_keep_their_quote_and_know_when_it_is_mine() {
    let mut s = store();
    let quote = |id: &str, sender: &str| NewQuote {
        msg_id: id.into(),
        sender: Some(sender.into()),
        preview: "the original".into(),
        chat: None,
    };
    s.write(|w| {
        w.set_meta("own_pn", "555@s.whatsapp.net")?;
        w.set_contact(A, Some("Asha"), None)?;
        let mut m = msg(A, A, "2", 2, "a reply");
        m.quote = Some(quote("1", "555@s.whatsapp.net"));
        w.insert_message(&m)?;
        let mut m = msg(A, ME, "3", 3, "my reply");
        m.quote = Some(quote("2", A_LID));
        w.add_alias(A_LID, A)?;
        w.insert_message(&m)
    })
    .unwrap();
    let m = s.messages(A, None, 10).unwrap();
    let q = m[0].quote.clone().unwrap();
    assert_eq!((q.msg_id.as_str(), q.author.as_deref()), ("1", Some("You")));
    assert_eq!(q.preview, "the original");
    // Quoted by linked id, shown by name through the alias.
    assert_eq!(m[1].quote.clone().unwrap().author.as_deref(), Some("Asha"));
}

#[test]
fn quoted_locations_require_the_right_chat_and_an_unambiguous_sender() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "same", 1, "another conversation"))?;
        w.insert_message(&msg(G, A, "same", 2, "first"))?;
        w.insert_message(&msg(G, B, "same", 3, "second"))?;
        let mut m = msg(G, ME, "reply", 4, "answer");
        m.quote = Some(NewQuote {
            msg_id: "same".into(),
            sender: Some(B.into()),
            preview: "second".into(),
            chat: None,
        });
        w.insert_message(&m)?;
        m.msg_id = "unknown".into();
        m.quote.as_mut().unwrap().sender = None;
        w.insert_message(&m)
    })
    .unwrap();
    let messages = s.messages(G, None, 10).unwrap();
    assert_eq!(
        s.quoted_location(G, messages[2].row).unwrap(),
        Some((G.to_owned(), messages[1].row, 3))
    );
    assert_eq!(s.quoted_location(A, messages[2].row).unwrap(), None);
    assert_eq!(s.quoted_location(G, messages[3].row).unwrap(), None);
}

#[test]
fn outgoing_replies_carry_the_quoted_message() {
    let mut s = store();
    s.write(|w| w.insert_message(&msg(A, A, "Q1", 1, "question?")))
        .unwrap();
    let quoted_row = s.messages(A, None, 10).unwrap()[0].row;
    s.write(|w| w.queue_text(A, "X1", "answer", 2, Some(quoted_row)))
        .unwrap();
    let out = s.write(|w| w.outbox_pending()).unwrap();
    let q = out[0].quote.clone().unwrap();
    assert_eq!((q.msg_id.as_str(), q.sender.as_str()), ("Q1", A));
    assert_eq!(q.preview, "question?");
    assert_eq!(q.raw.as_deref(), Some(&b"raw"[..]));
    assert_eq!(q.chat, None);
    // And the reply shows its quote locally right away.
    let shown = s.messages(A, None, 10).unwrap()[1].quote.clone().unwrap();
    assert_eq!(shown.preview, "question?");
}

#[test]
fn a_private_reply_quotes_from_its_group() {
    let mut s = store();
    // The same id in their own chat isn't what is quoted.
    s.write(|w| {
        w.insert_message(&msg(A, A, "Q1", 1, "something else"))?;
        w.insert_message(&msg(G, A, "Q1", 2, "question?"))
    })
    .unwrap();
    let quoted = s.messages(G, None, 10).unwrap()[0].row;
    s.write(|w| w.queue_text(A, "X1", "answer", 3, Some(quoted)))
        .unwrap();
    let out = s.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(out[0].chat_jid, A);
    let q = out[0].quote.clone().unwrap();
    assert_eq!((q.chat.as_deref(), q.sender.as_str()), (Some(G), A));
    assert_eq!(q.preview, "question?");
    assert_eq!(q.raw.as_deref(), Some(&b"raw"[..]));
    let reply = s.messages(A, None, 10).unwrap()[1].clone();
    let shown = reply.quote.unwrap();
    assert_eq!((shown.preview.as_str(), &shown.group), ("question?", &None));
    s.write(|w| {
        w.set_contact(A, Some("Asha"), None)?;
        w.tx.execute("UPDATE chats SET name = 'Hike' WHERE jid = ?1", [G])?;
        w.queue_text(A, "X2", "and here", 4, Some(reply.row))
    })
    .unwrap();
    let shown = s.messages(A, None, 10).unwrap();
    let heading = |ix: usize| shown[ix].quote.as_ref().unwrap().heading();
    assert_eq!(heading(1).as_deref(), Some("Asha · Hike"));
    assert_eq!(heading(2).as_deref(), Some("You"));
    assert_eq!(
        s.quoted_location(A, reply.row).unwrap(),
        Some((G.to_owned(), quoted, 2))
    );
}

#[test]
fn reactions_group_by_emoji_and_keep_only_the_newest() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(G, A, "1", 1, "hello"))?;
        w.react(G, "1", A, false, "👍", 10)?;
        w.react(G, "1", B, false, "👍", 11)?;
        w.react(G, "1", ME, true, "❤️", 12)?;
        // Asha changes her mind; then an older event arrives late.
        w.react(G, "1", A, false, "😂", 20)?;
        w.react(G, "1", A, false, "👍", 15)?;
        // And we take ours back.
        w.react(G, "1", ME, true, "", 30)?;
        w.react(G, "1", ME, true, "❤️", 25)
    })
    .unwrap();
    let m = s.messages(G, None, 10).unwrap();
    let r: Vec<_> = m[0]
        .reactions
        .iter()
        .map(|r| (r.emoji.as_str(), r.count, r.mine))
        .collect();
    assert_eq!(r, vec![("👍", 1, false), ("😂", 1, false)]);
    // Who they are, ours first and the ones taken back left out.
    s.write(|w| {
        w.set_contact(A, Some("Asha"), None)?;
        w.react(G, "1", ME, true, "👍", 31)
    })
    .unwrap();
    let who: Vec<_> = s
        .reactors(m[0].row)
        .unwrap()
        .into_iter()
        .map(|r| (r.name, r.emoji))
        .collect();
    assert_eq!(who.len(), 3);
    assert_eq!(who[0], ("You".to_owned(), "👍".to_owned()));
    assert_eq!(who[1], ("Asha".to_owned(), "😂".to_owned()));
}

#[test]
fn a_failed_reaction_is_put_back() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "hello"))?;
        w.react(A, "1", ME, true, "👍", 10)
    })
    .unwrap();
    let row = s.messages(A, None, 10).unwrap()[0].row;
    let target = s.write(|w| w.message_target(row)).unwrap().unwrap();
    assert_eq!(target.mine, Some(("👍".to_owned(), 10)));
    s.write(|w| {
        w.react(A, "1", ME, true, "❤️", 20)?;
        w.restore_reaction(A, "1", target.mine.as_ref())
    })
    .unwrap();
    assert_eq!(s.messages(A, None, 10).unwrap()[0].reactions[0].emoji, "👍");
    s.write(|w| w.restore_reaction(A, "1", None)).unwrap();
    assert!(s.messages(A, None, 10).unwrap()[0].reactions.is_empty());
}

#[test]
fn messages_deleted_for_me_stay_gone() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "secret"))?;
        w.insert_message(&msg(A, A, "2", 2, "kept"))?;
        w.hide(A, A, false, "1")?;
        // History sync delivers it again.
        assert!(!w.insert_message(&msg(A, A, "1", 1, "secret"))?);
        Ok(())
    })
    .unwrap();
    let m = s.messages(A, None, 10).unwrap();
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].body.as_deref(), Some("kept"));
}

#[test]
fn search_finds_words_and_prefixes_and_follows_edits() {
    let mut s = store();
    s.write(|w| {
        w.set_contact(A, Some("Asha"), None)?;
        w.insert_message(&msg(A, A, "1", 1, "Café at noon?"))?;
        w.insert_message(&msg(A, ME, "2", 2, "see you at the cafe"))?;
        w.insert_message(&msg(G, B, "3", 3, "lunch plans"))?;
        w.insert_message(&msg(G, A, "4", 4, "\"quoted\" OR NOT"))?;
        Ok(())
    })
    .unwrap();
    fn ids(s: &Store, q: &str, chat: Option<&str>) -> Vec<i64> {
        s.search(q, chat, None, 10)
            .unwrap()
            .iter()
            .map(|h| h.ts)
            .collect()
    }
    // Accents fold, newest first, unfinished last word matches.
    assert_eq!(ids(&s, "cafe", None), vec![2, 1]);
    assert_eq!(ids(&s, "caf", None), vec![2, 1]);
    assert_eq!(ids(&s, "see caf", None), vec![2]);
    assert_eq!(ids(&s, "lunch", Some(A)), Vec::<i64>::new());
    // Query syntax typed by the user is just text.
    assert_eq!(ids(&s, "\"quoted\" OR", None), vec![4]);
    assert!(ids(&s, "   ", None).is_empty());
    let hit = &s.search("noon", None, None, 10).unwrap()[0];
    assert_eq!(
        (hit.author.as_str(), hit.chat_name.as_str()),
        ("Asha", "Asha")
    );
    // Edits and deletes keep the index right.
    s.write(|w| {
        w.edit(A, A, false, "1", "tea later", 1)?;
        w.revoke(A, ME, true, "2")
    })
    .unwrap();
    assert!(ids(&s, "cafe", None).is_empty());
    assert_eq!(ids(&s, "tea", None), vec![1]);
}

#[test]
fn a_chats_own_background_is_kept_and_follows_its_person() {
    let mut s = store();
    let get = |s: &Store| s.chats().unwrap()[0].background;
    s.write(|w| {
        w.insert_message(&msg(A_LID, A_LID, "1", 1, "hi"))?;
        w.set_background(A_LID, Some(ChatColour::Rose))
    })
    .unwrap();
    assert_eq!(get(&s), Some(ChatColour::Rose));
    // Their number turns up: the same chat under another address.
    s.write(|w| w.add_alias(A_LID, A)).unwrap();
    assert_eq!(s.chats().unwrap()[0].jid, A);
    assert_eq!(get(&s), Some(ChatColour::Rose));
    s.write(|w| w.set_background(A, None)).unwrap();
    assert_eq!(get(&s), None);
    // Every colour is found again by what is kept of it.
    for colour in ChatColour::ALL {
        assert_eq!(ChatColour::named(colour.label()), Some(colour));
    }
}

#[test]
fn drafts_are_kept_and_cleared() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "hi"))?;
        w.set_draft(A, "half a thought")
    })
    .unwrap();
    assert_eq!(
        s.chats().unwrap()[0].draft.as_deref(),
        Some("half a thought")
    );
    s.write(|w| w.set_draft(A, "  ")).unwrap();
    assert_eq!(s.chats().unwrap()[0].draft, None);
}

fn sticker_raw(hash: u8) -> Vec<u8> {
    use whatsapp_rust::waproto::protobuf::{Message as _, MessageField};
    use whatsapp_rust::waproto::whatsapp as wa;
    let mut sticker = wa::message::StickerMessage::default();
    sticker.file_sha256 = Some(vec![hash; 32]);
    sticker.media_key = Some(vec![1; 32]);
    sticker.direct_path = Some(format!("/v/{hash}"));
    let mut m = wa::Message::default();
    m.sticker_message = MessageField::some(sticker);
    m.encode_to_vec()
}

#[test]
fn recent_stickers_are_newest_first_and_each_file_once() {
    let mut s = store();
    s.write(|w| {
        for (id, ts, raw) in [
            ("1", 1, Some(sticker_raw(1))),
            ("2", 2, Some(sticker_raw(2))),
            ("3", 3, Some(sticker_raw(1))),
            ("4", 4, None),
        ] {
            let mut m = msg(A, A, id, ts, "");
            (m.kind, m.body, m.raw) = (Kind::Sticker, None, raw);
            w.insert_message(&m)?;
        }
        w.insert_message(&msg(A, A, "t", 5, "just text"))?;
        Ok(())
    })
    .unwrap();
    let ids = |s: &Store| -> Vec<String> {
        s.recent_stickers(10)
            .unwrap()
            .into_iter()
            .map(|m| m.msg_id)
            .collect()
    };
    assert_eq!(ids(&s), ["3", "2"]);
    assert_eq!(s.recent_stickers(1).unwrap().len(), 1);

    // Sending one again is a new sticker, not a forward.
    let row = s.recent_stickers(1).unwrap()[0].row;
    s.write(|w| {
        assert!(w.queue_sticker(G, "S1", row, 10)?);
        let text = s_row(w, A, "t");
        assert!(!w.queue_sticker(G, "S2", text, 11)?);
        Ok(())
    })
    .unwrap();
    let out = s.write(|w| w.outbox_pending()).unwrap();
    assert_eq!(out.len(), 1);
    assert!(out[0].forward.is_none() && out[0].media.is_some());
    let sent = &s.messages(G, None, 10).unwrap()[0];
    assert!(sent.from_me && !sent.forwarded && sent.kind == Kind::Sticker);
    // The new one is in the list too, but it's the same file.
    assert_eq!(ids(&s), ["S1", "2"]);
}

fn s_row(w: &Writer<'_>, chat: &str, id: &str) -> i64 {
    w.tx.query_row(
        "SELECT row FROM messages WHERE chat_jid=?1 AND msg_id=?2",
        [chat, id],
        |r| r.get(0),
    )
    .unwrap()
}

#[test]
fn forwards_carry_the_original_or_fall_back_to_text() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 1, "pass it on"))?;
        let mut no_raw = msg(A, A, "2", 2, "old text");
        no_raw.raw = None;
        w.insert_message(&no_raw)?;
        let mut photo = msg(A, A, "3", 3, "");
        (photo.kind, photo.body, photo.raw) = (Kind::Image, None, None);
        w.insert_message(&photo)
    })
    .unwrap();
    let rows: Vec<i64> = s
        .messages(A, None, 10)
        .unwrap()
        .iter()
        .map(|m| m.row)
        .collect();
    s.write(|w| {
        assert!(w.queue_forward(G, "F1", rows[0], 10)?);
        assert!(w.queue_forward(G, "F2", rows[1], 11)?);
        // A photo whose original wasn't kept can't be sent on.
        assert!(!w.queue_forward(G, "F3", rows[2], 12)?);
        Ok(())
    })
    .unwrap();
    let out = s.write(|w| w.outbox_pending()).unwrap();
    assert!(matches!(out[0].forward, Some(ForwardBody::Raw(_))));
    assert!(matches!(out[1].forward, Some(ForwardBody::Text)));
    assert_eq!(out.len(), 2);
    let shown = s.messages(G, None, 10).unwrap();
    assert!(shown.iter().all(|m| m.forwarded && m.from_me));
}

#[test]
fn rejected_sends_are_marked_failed() {
    let mut s = store();
    s.write(|w| w.queue_text(A, "X1", "hi", 10, None)).unwrap();
    s.write(|w| w.server_ack("X1", false)).unwrap();
    assert_eq!(s.messages(A, None, 10).unwrap()[0].status, Status::Failed);
}

/// What an import leaves in the search index, whatever happened to its
/// messages on the way.
#[test]
fn an_import_is_searchable_and_keeps_the_index_sound() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "old", 1, "first words"))?;
        w.insert_message(&msg(A, A, "last", 2, "second words"))
    })
    .unwrap();
    s.import(|w| {
        // Its row is free again, and the next message takes it.
        w.revoke(A, A, false, "old")?;
        w.hide(A, A, false, "last")?;
        w.insert_message(&msg(A, A, "n1", 3, "third words"))?;
        w.insert_message(&msg(A, A, "n2", 4, "fourth words"))?;
        w.insert_message(&msg(A, A, "n3", 5, "fifth words"))?;
        w.edit(A, A, false, "n2", "changed words", 1)?;
        w.revoke(A, A, false, "n3")
    })
    .unwrap();
    let found = |s: &Store, q: &str| s.search(q, None, None, 10).unwrap().len();
    assert_eq!(found(&s, "words"), 2);
    assert_eq!(found(&s, "changed"), 1);
    for gone in ["first", "second", "fourth", "fifth"] {
        assert_eq!(found(&s, gone), 0, "{gone}");
    }
    // One that fails leaves nothing held back.
    assert!(
        s.import(|w| -> Result<()> {
            w.insert_message(&msg(A, A, "n4", 6, "sixth words"))?;
            anyhow::bail!("stop")
        })
        .is_err()
    );
    s.write(|w| w.insert_message(&msg(A, A, "n5", 7, "seventh words")))
        .unwrap();
    assert_eq!(found(&s, "sixth"), 0);
    assert_eq!(found(&s, "seventh"), 1);
    s.conn
        .execute_batch(
            "INSERT INTO messages_fts (messages_fts, rank) VALUES ('integrity-check', 1)",
        )
        .unwrap();
}

#[test]
fn hearing_the_same_again_is_no_change() {
    let mut s = store();
    s.write(|w| {
        w.set_contact(A, Some("Asha Rao"), Some("Asha"))?;
        w.insert_message(&msg(A, A, "m1", 1, "hello"))
    })
    .unwrap();
    let before = s.thread_version(A).unwrap();
    s.write(|w| {
        w.set_contact(A, None, Some("Asha"))?;
        w.insert_message(&msg(A, A, "m1", 1, "hello"))
    })
    .unwrap();
    assert_eq!(s.thread_version(A).unwrap(), before);
    s.write(|w| w.set_contact(A, None, Some("Asha R"))).unwrap();
    assert_ne!(s.thread_version(A).unwrap(), before);
    assert_eq!(s.chat_name(A).unwrap(), "Asha Rao");
}

#[test]
fn a_refresh_reads_what_is_loaded_and_newer() {
    let mut s = store();
    s.write(|w| {
        for i in 0..700 {
            // Several share a second: their rows order them.
            w.insert_message(&msg(A, A, &format!("m{i}"), 1 + i / 3, "x"))?;
            w.react(A, &format!("m{i}"), B, false, "👍", 1)?;
        }
        Ok(())
    })
    .unwrap();
    let all = s.messages(A, None, 1000).unwrap();
    for at in [0, 1, 350, 640, 699] {
        let from = (all[at].ts, all[at].row);
        assert_eq!(s.messages_from(A, from).unwrap(), all[at..], "{at}");
    }
}

#[test]
fn a_chat_version_moves_only_with_its_own_changes() {
    let mut db = store();
    let start = db.thread_version(A).unwrap();
    db.write(|w| w.insert_message(&msg(A, A, "1", 1, "hi")))
        .unwrap();
    let after_message = db.thread_version(A).unwrap();
    assert_ne!(after_message, start);

    // Another chat's message leaves it alone.
    db.write(|w| w.insert_message(&msg(B, B, "2", 2, "hello")))
        .unwrap();
    assert_eq!(db.thread_version(A).unwrap(), after_message);

    db.write(|w| w.react(A, "1", B, false, "👍", 3)).unwrap();
    let after_reaction = db.thread_version(A).unwrap();
    assert_ne!(after_reaction, after_message);

    // Names show in every chat.
    db.write(|w| w.set_contact(B, Some("Bea"), None)).unwrap();
    assert_ne!(db.thread_version(A).unwrap().1, after_reaction.1);
}

#[test]
fn receipts_never_move_ticks_back() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, ME, "1", 10, "hi"))?;
        w.apply_receipt(A, &["1".into()], Status::Read)?;
        w.apply_receipt(A, &["1".into()], Status::Delivered)
    })
    .unwrap();
    assert_eq!(s.messages(A, None, 50).unwrap()[0].status, Status::Read);
}

#[test]
fn learning_an_alias_cannot_restore_deleted_content() {
    for (deleted, original) in [(A_LID, A), (A, A_LID)] {
        let mut s = store();
        s.write(|w| {
            w.hide(deleted, deleted, false, "hidden")?;
            w.revoke(G, deleted, false, "revoked")?;
            w.insert_message(&msg(original, original, "hidden", 10, "secret"))?;
            w.insert_message(&msg(G, original, "revoked", 11, "secret"))?;
            w.insert_message(&msg(G, B, "revoked", 12, "other sender"))?;
            w.add_alias(A_LID, A)?;
            assert!(!w.insert_message(&msg(original, original, "hidden", 10, "secret"))?);
            Ok(())
        })
        .unwrap();
        assert!(s.messages(A, None, 10).unwrap().is_empty());
        let group = s.messages(G, None, 10).unwrap();
        assert_eq!(group.len(), 2);
        assert_eq!(group[0].kind, Kind::Deleted);
        assert_eq!(group[1].body.as_deref(), Some("other sender"));
        assert!(s.search("secret", None, None, 10).unwrap().is_empty());
    }
}

#[test]
fn migration_reconciles_earlier_aliases() {
    let mut s = store();
    s.write(|w| {
        w.hide(A_LID, A_LID, false, "old")?;
        w.insert_message(&msg(A, A, "old", 10, "secret"))?;
        w.tx.run("INSERT INTO aliases VALUES (?1, ?2)", params![A_LID, A])?;
        Ok(())
    })
    .unwrap();
    super::migration_tests::rewind(&s.conn, 32);
    s.migrate().unwrap();
    assert!(s.messages(A, None, 10).unwrap().is_empty());
    assert!(
        !s.write(|w| w.insert_message(&msg(A, A, "old", 10, "secret")))
            .unwrap()
    );
}

#[test]
fn alias_merges_two_chats_for_one_person() {
    let mut s = store();
    s.write(|w| {
        w.insert_message(&msg(A, A, "1", 10, "old"))?;
        w.insert_message(&msg(A_LID, A_LID, "2", 20, "new"))?;
        w.insert_message(&msg(A_LID, A_LID, "1", 10, "old dup"))?;
        w.set_draft(A_LID, "unfinished")?;
        w.set_muted(A_LID, -1)?;
        w.set_muted(A, 1000)?;
        w.add_alias(A_LID, A)
    })
    .unwrap();
    let chats = s.chats().unwrap();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].jid, A);
    assert_eq!(chats[0].draft.as_deref(), Some("unfinished"));
    assert!(chats[0].muted);
    assert_eq!(s.messages(A, None, 50).unwrap().len(), 2);
    // Later messages under the alias land in the same chat.
    s.write(|w| {
        w.insert_message(&msg(A_LID, A_LID, "3", 30, "later"))
            .map(|_| ())
    })
    .unwrap();
    assert_eq!(s.messages(A, None, 50).unwrap().len(), 3);
}

#[test]
fn pages_go_backwards_without_gaps() {
    let mut s = store();
    s.write(|w| {
        for i in 0..25 {
            w.insert_message(&msg(A, A, &i.to_string(), i, "m"))?;
        }
        Ok(())
    })
    .unwrap();
    let newest = s.messages(A, None, 10).unwrap();
    assert_eq!(newest.first().unwrap().ts, 15);
    let older = s
        .messages(A, Some((newest[0].ts, newest[0].row)), 10)
        .unwrap();
    assert_eq!(older.last().unwrap().ts, 14);
    assert_eq!(older.first().unwrap().ts, 5);
    let from = s.messages_from(A, (older[0].ts, older[0].row)).unwrap();
    assert_eq!(from.len(), 20);
    assert_eq!(from.first().unwrap().ts, 5);
}

#[test]
fn search_goes_on_page_after_page_without_gaps_or_repeats() {
    let mut s = store();
    s.write(|w| {
        // Several in the same second, across two chats.
        for i in 0..257 {
            let chat = if i % 3 == 0 { A } else { B };
            w.insert_message(&msg(chat, chat, &format!("m{i}"), 100 + i / 10, "lunch"))?;
        }
        Ok(())
    })
    .unwrap();
    let (mut seen, mut last) = (Vec::new(), None);
    loop {
        let page = s.search("lunch", None, last, 50).unwrap();
        let Some(end) = page.last() else { break };
        last = Some((end.ts, end.row));
        seen.extend(page.iter().map(|h| (h.ts, h.row)));
    }
    assert_eq!(seen.len(), 257);
    assert!(seen.is_sorted_by(|a, b| a > b), "newest first, each once");
}

#[test]
fn a_running_search_can_be_stopped_and_the_next_one_works() {
    let mut s = store();
    s.write(|w| w.insert_message(&msg(A, A, "1", 1, "hi")))
        .unwrap();
    let stop = s.conn.get_interrupt_handle();
    // Stopping when nothing runs does nothing.
    stop.interrupt();
    assert_eq!(s.search("hi", None, None, 5).unwrap().len(), 1);
    let stopper = std::thread::spawn(move || {
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(5));
            stop.interrupt();
        }
    });
    let endless: rusqlite::Result<i64> = s.conn.query_row(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n) SELECT COUNT(*) FROM n",
        [],
        |r| r.get(0),
    );
    assert!(was_stopped(&endless.unwrap_err().into()));
    stopper.join().unwrap();
    assert_eq!(s.search("hi", None, None, 5).unwrap().len(), 1);
}
