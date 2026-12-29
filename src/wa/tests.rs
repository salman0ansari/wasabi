use super::*;

/// Who a deletion is reported for, and what goes.
#[test]
fn plugins_hear_of_deletions_by_others_once() {
    use waproto::protobuf::MessageField;
    const DM: &str = "123@s.whatsapp.net";
    const GROUP: &str = "55-66@g.us";
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    let info = |chat: &str, sender: &str, mine: bool, id: &str, ts: i64| {
        let mut info = MessageInfo::default();
        info.source.chat = chat.parse().unwrap();
        info.source.sender = sender.parse().unwrap();
        info.source.is_from_me = mine;
        info.id = id.into();
        info.timestamp = whatsapp_rust::wacore::time::from_secs_or_now(ts);
        info
    };
    let revoke = |id: &str, mine: bool, participant: Option<&str>| {
        let mut key = wa::MessageKey::default();
        key.id = Some(id.into());
        key.from_me = Some(mine);
        key.participant = participant.map(str::to_owned);
        let mut pm = wa::message::ProtocolMessage::default();
        pm.key = MessageField::some(key);
        pm.r#type = Some(wa::message::protocol_message::Type::Revoke);
        let mut m = wa::Message::default();
        m.protocol_message = MessageField::some(pm);
        m
    };
    let mut live = |message: &wa::Message, info: &MessageInfo| {
        db.write(|w| ingest_live(w, message, info)).unwrap()
    };
    let text = wa::Message::text("secret");

    // Someone else deletes their own: reported with the original's
    // details and text, then never again.
    live(&text, &info(DM, DM, false, "a", 10));
    let gone = live(&revoke("a", true, None), &info(DM, DM, false, "r1", 20)).unwrap();
    assert_eq!(
        (gone.chat.as_str(), gone.sender.as_str(), gone.id.as_str()),
        (DM, DM, "a")
    );
    assert_eq!(
        (gone.ts, gone.from_me, gone.kind, gone.body.as_deref()),
        (10, false, Kind::Deleted, Some("secret"))
    );
    assert!(live(&revoke("a", true, None), &info(DM, DM, false, "r2", 21)).is_none());

    // I delete mine, from the phone: not reported.
    live(&text, &info(DM, DM, true, "b", 30));
    assert!(live(&revoke("b", true, None), &info(DM, DM, true, "r3", 31)).is_none());

    // View-once is never kept, so never reported.
    let mut image = wa::message::ImageMessage::default();
    image.view_once = Some(true);
    let mut once = wa::Message::default();
    once.image_message = MessageField::some(image);
    live(&once, &info(DM, DM, false, "c", 40));
    assert!(live(&revoke("c", true, None), &info(DM, DM, false, "r4", 41)).is_none());

    // Status posts stay out of plugins.
    let status = crate::store::STATUS;
    live(&text, &info(status, DM, false, "d", 50));
    assert!(live(&revoke("d", true, None), &info(status, DM, false, "r5", 51)).is_none());

    // Never received.
    assert!(live(&revoke("e", true, None), &info(DM, DM, false, "r6", 60)).is_none());

    // A group admin deletes someone's message: the author's, not theirs.
    let author = "777@s.whatsapp.net";
    let admin = "888@s.whatsapp.net";
    live(&text, &info(GROUP, author, false, "f", 70));
    let gone = live(
        &revoke("f", false, Some(author)),
        &info(GROUP, admin, false, "r7", 71),
    )
    .unwrap();
    assert_eq!((gone.sender.as_str(), gone.ts), (author, 70));

    // ...or mine, named by either of my addresses.
    drop(live);
    db.write(|w| {
        w.set_meta("own_pn", "555@s.whatsapp.net")?;
        w.set_meta("own_lid", "999@lid")
    })
    .unwrap();
    let mut live = |message: &wa::Message, info: &MessageInfo| {
        db.write(|w| ingest_live(w, message, info)).unwrap()
    };
    for (id, me) in [("h", "555@s.whatsapp.net"), ("i", "999@lid")] {
        live(&text, &info(GROUP, me, true, id, 72));
        let gone = live(
            &revoke(id, false, Some(me)),
            &info(GROUP, admin, false, id, 73),
        );
        let gone = gone.unwrap();
        assert_eq!((gone.sender.as_str(), gone.from_me), (ME, true));
        assert_eq!(gone.body.as_deref(), Some("secret"));
    }

    // Deleted by history sync or an older page (not live): silent.
    live(&text, &info(DM, DM, false, "g", 80));
    let quiet = db
        .write(|w| {
            apply_content(
                w,
                DM,
                DM,
                false,
                "r8",
                81,
                &revoke("g", true, None),
                Status::Delivered,
                false,
            )
        })
        .unwrap();
    assert!(quiet.is_none());

    // However it was reported, nothing of the originals is left.
    let left = db.messages(DM, None, 50).unwrap();
    for id in ["a", "b", "g"] {
        let m = left.iter().find(|m| m.msg_id == id).unwrap();
        assert_eq!((m.kind, m.body.as_deref()), (Kind::Deleted, None), "{id}");
    }
    let left = db.messages(GROUP, None, 50).unwrap();
    assert_eq!(left.len(), 3);
    assert!(
        left.iter()
            .all(|m| m.kind == Kind::Deleted && m.body.is_none())
    );
}

/// Deleting leaves unread counts alone, and takes what plugins made of
/// the text with it, but not what they say about the deletion.
#[test]
fn a_deletion_replaces_what_plugins_showed() {
    use crate::plugins::Shown;
    const DM: &str = "123@s.whatsapp.net";
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    db.write(|w| {
        let m = wa::Message::text("secret");
        apply_content(w, DM, DM, false, "a", 10, &m, Status::Delivered, true)?;
        w.plugin_shown(DM, DM, "a", "Upper", &Shown::Replace("SECRET".into()))
    })
    .unwrap();
    let unread = db.chats().unwrap()[0].unread;
    db.write(|w| {
        w.revoke(DM, DM, false, "a")?;
        w.plugin_shown(DM, DM, "a", "Keep", &Shown::Note("Deleted: secret".into()))?;
        // The same deletion again.
        w.revoke(DM, DM, false, "a")?;
        assert!(w.is_deleted(DM, DM, "a")?);
        Ok(())
    })
    .unwrap();
    assert_eq!(db.chats().unwrap()[0].unread, unread);
    let view = db.messages(DM, None, 5).unwrap()[0].plugin.clone().unwrap();
    assert_eq!(view.replaced, None);
    assert_eq!(view.notes, [("Deleted: secret".into(), "Keep".into())]);
}

#[test]
fn chat_changes_show_at_once_and_can_be_put_back() {
    let chat = "123@s.whatsapp.net";
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    db.write(|w| {
        w.upsert_chat(chat, Some("Asha"), Some(0), None, Some(true))?;
        w.set_muted(chat, 5_000)?;
        let start = w.chat_flags(chat)?;
        for action in [
            ChatAction::Mute(-1),
            ChatAction::Mute(0),
            ChatAction::Pin(true),
            ChatAction::Archive(false),
            ChatAction::Favorite(true),
            ChatAction::MarkUnread,
        ] {
            let before = change_chat(w, chat, action)?.unwrap();
            assert_ne!(w.chat_flags(chat)?, start, "{action:?} shows");
            restore_chat(w, chat, before)?;
            assert_eq!(w.chat_flags(chat)?, start, "{action:?} is undone");
        }
        // Marking an unread chat unread changes nothing, so a failure
        // mustn't mark it read. What can't be undone waits.
        w.upsert_chat(chat, None, Some(3), None, None)?;
        assert_eq!(change_chat(w, chat, ChatAction::MarkUnread)?, None);
        assert_eq!(change_chat(w, chat, ChatAction::Clear)?, None);
        assert_eq!(w.chat_flags(chat)?.unread, 3);
        Ok(())
    })
    .unwrap();
}

#[test]
fn older_pages_preserve_current_chat_settings_and_do_not_duplicate_messages() {
    use waproto::protobuf::MessageField;
    let chat = "123@s.whatsapp.net";
    let mut db = Store::open(std::path::Path::new(":memory:")).unwrap();
    db.write(|w| {
        w.upsert_chat(chat, Some("Current"), Some(3), Some(true), Some(true))?;
        w.queue_text(chat, "now", "latest", 20, None)
    })
    .unwrap();
    let before = db.chats().unwrap();

    let mut key = wa::MessageKey::default();
    key.id = Some("old".into());
    key.from_me = Some(false);
    let mut info = wa::WebMessageInfo::default();
    info.message_timestamp = Some(10);
    info.key = MessageField::some(key);
    info.message = MessageField::some(wa::Message::text("earlier"));
    let mut entry = wa::HistorySyncMsg::default();
    entry.message = MessageField::some(info);
    let mut conv = wa::Conversation::default();
    conv.id = chat.into();
    conv.name = Some("Old name".into());
    conv.unread_count = Some(0);
    conv.archived = Some(false);
    conv.pinned = Some(0);
    conv.messages.push(entry);
    let mut page = wa::HistorySync::default();
    page.sync_type = wa::history_sync::HistorySyncType::OnDemand;
    page.conversations.push(conv);
    for _ in 0..2 {
        db.write(|w| ingest_history(w, &page)).unwrap();
    }
    assert_eq!(db.chats().unwrap(), before);
    let rows = db.messages(chat, None, 10).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].msg_id, "old");
    assert_eq!(rows[1].msg_id, "now");
}

#[test]
fn whatsapps_call_records_say_how_the_call_went() {
    use wa::message::call_log_message::CallOutcome;
    let mut log = wa::message::CallLogMessage::default();
    log.call_outcome = Some(CallOutcome::MISSED);
    assert_eq!(call_line(&log, false), "Missed voice call");
    assert_eq!(call_line(&log, true), "Voice call · No answer");
    log.call_outcome = Some(CallOutcome::CONNECTED);
    log.duration_secs = Some(75);
    log.is_video = Some(true);
    assert_eq!(call_line(&log, false), "Video call · 1:15");
}

#[test]
fn plain_text_is_shown() {
    let m = wa::Message::text("hello");
    assert!(matches!(classify(&m), Content::Show(Kind::Text, Some(t)) if t == "hello"));
}

#[test]
fn reads_top_level_field_numbers() {
    // field 1 (string "hi"), field 35 (varint 1)
    let bytes = [0x0a, 2, b'h', b'i', 0x98, 0x02, 1];
    assert_eq!(top_level_fields(&bytes), vec![1, 35]);
}

#[test]
fn bookkeeping_messages_are_skipped() {
    use waproto::protobuf::MessageField;
    let mut vote = wa::Message::default();
    vote.poll_update_message = MessageField::some(Default::default());
    assert!(matches!(classify(&vote), Content::Skip));
    let mut pin = wa::Message::default();
    pin.pin_in_chat_message = MessageField::some(Default::default());
    assert!(matches!(classify(&pin), Content::Skip));
}

#[test]
fn round_videos_and_events_are_shown() {
    use waproto::protobuf::MessageField;
    let mut ptv = wa::Message::default();
    ptv.ptv_message = MessageField::some(Default::default());
    assert!(matches!(classify(&ptv), Content::Show(Kind::Video, None)));
    let mut event = wa::Message::default();
    let mut e = wa::message::EventMessage::default();
    e.name = Some("Dinner".into());
    event.event_message = MessageField::some(e);
    assert!(matches!(classify(&event), Content::Show(Kind::Event, Some(n)) if n == "Dinner"));
}

#[test]
fn message_ids_look_like_whatsapp_ones() {
    let id = new_message_id();
    assert_eq!(id.len(), 22);
    assert!(id.starts_with("3EB0"));
    assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
    assert_ne!(id, new_message_id());
}

#[test]
fn invite_codes_come_out_of_links() {
    assert_eq!(
        invite_code("https://chat.whatsapp.com/AbC123xyz"),
        Some("AbC123xyz")
    );
    assert_eq!(invite_code(" chat.whatsapp.com/AbC123/ "), Some("AbC123"));
    assert_eq!(invite_code("AbC123?utm=x"), Some("AbC123"));
    assert_eq!(invite_code("https://example.com/a b"), None);
    assert_eq!(invite_code(""), None);
}

#[test]
fn votes_map_back_to_options() {
    use whatsapp_rust::wacore::poll::compute_option_hash;
    let options = ["Pizza".to_owned(), "Sushi".to_owned(), "Tacos".to_owned()];
    let hashes = vec![
        compute_option_hash("Tacos").to_vec(),
        compute_option_hash("Pizza").to_vec(),
    ];
    assert_eq!(chosen(&options, &hashes), [0, 2]);
    assert!(chosen(&options, &[]).is_empty());

    let mut key = wa::MessageKey::default();
    key.id = Some("POLL".into());
    let mut enc = wa::message::PollEncValue::default();
    enc.enc_payload = Some(vec![1, 2]);
    enc.enc_iv = Some(vec![3]);
    let mut update = wa::message::PollUpdateMessage::default();
    update.poll_creation_message_key = waproto::protobuf::MessageField::some(key);
    update.vote = waproto::protobuf::MessageField::some(enc);
    let mut m = wa::Message::default();
    m.poll_update_message = waproto::protobuf::MessageField::some(update);
    assert!(matches!(classify(&m), Content::Vote { poll_id, .. } if poll_id == "POLL"));
}

#[test]
fn pins_are_recognised_with_their_duration() {
    use wa::message::pin_in_chat_message::Type;
    let pin = |kind: Type, secs: Option<u32>| {
        let mut key = wa::MessageKey::default();
        key.id = Some("ABC".into());
        let mut p = wa::message::PinInChatMessage::default();
        p.key = waproto::protobuf::MessageField::some(key);
        p.r#type = Some(kind);
        p.sender_timestamp_ms = Some(5000);
        let mut m = wa::Message::default();
        m.pin_in_chat_message = waproto::protobuf::MessageField::some(p);
        if let Some(secs) = secs {
            let mut info = wa::MessageContextInfo::default();
            info.message_add_on_duration_in_secs = Some(secs);
            m.message_context_info = waproto::protobuf::MessageField::some(info);
        }
        classify(&m)
    };
    assert!(matches!(
        pin(Type::PinForAll, Some(86_400)),
        Content::Pin { id, secs: Some(86_400), ts_ms: 5000 } if id == "ABC"
    ));
    assert!(matches!(
        pin(Type::PinForAll, None),
        Content::Pin {
            secs: Some(DEFAULT_PIN_SECS),
            ..
        }
    ));
    assert!(matches!(
        pin(Type::UnpinForAll, None),
        Content::Pin { secs: None, .. }
    ));
    assert!(matches!(
        pin_duration(86_400),
        whatsapp_rust::PinDuration::Hours24
    ));
    assert!(matches!(
        pin_duration(2_592_000),
        whatsapp_rust::PinDuration::Days30
    ));
}

#[test]
fn reactions_are_recognised() {
    let mut key = wa::MessageKey::default();
    key.id = Some("ABC".into());
    let mut reaction = wa::message::ReactionMessage::default();
    reaction.key = waproto::protobuf::MessageField::some(key);
    reaction.text = Some("👍".into());
    reaction.sender_timestamp_ms = Some(1234);
    let mut m = wa::Message::default();
    m.reaction_message = waproto::protobuf::MessageField::some(reaction);
    match classify(&m) {
        Content::React { id, emoji, ts_ms } => {
            assert_eq!((id.as_str(), emoji.as_str(), ts_ms), ("ABC", "👍", 1234));
        }
        _ => panic!("not a reaction"),
    }
}

#[test]
fn view_once_inside_a_device_wrapper_or_quote_is_never_kept() {
    use waproto::protobuf::MessageField;
    let mut image = wa::message::ImageMessage::default();
    image.caption = Some("private".into());
    let mut inner = wa::Message::default();
    inner.image_message = MessageField::some(image);
    let mut wrapper = wa::message::FutureProofMessage::default();
    wrapper.message = MessageField::some(inner);
    let mut once = wa::Message::default();
    once.view_once_message_v2 = MessageField::some(wrapper);
    let mut device = wa::message::DeviceSentMessage::default();
    let album_item = wacore::proto_helpers::wrap_as_album_child(once, Default::default());
    device.message = MessageField::some(album_item);
    let mut outer = wa::Message::default();
    outer.device_sent_message = MessageField::some(device);
    assert!(matches!(
        classify(&outer),
        Content::Show(Kind::ViewOnce, None)
    ));
    assert!(stored_bytes(&outer).is_none());

    let mut context = wa::ContextInfo::default();
    context.quoted_message = MessageField::some(outer);
    let reply = wa::Message::text_with_context("reply", context);
    assert!(stored_bytes(&reply).is_none());
    assert!(stored_bytes(&wa::Message::text("ordinary")).is_some());
}

#[test]
fn replies_carry_their_quote() {
    use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
    let original = wa::Message::text("the original");
    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some("ABC".into());
    context.participant = Some("111:3@s.whatsapp.net".into());
    context.quoted_message = waproto::protobuf::MessageField::from_box(Box::new(original));
    let reply = wa::Message::text_with_context("a reply", context);
    let q = quote_of(&reply).unwrap();
    assert_eq!(q.msg_id, "ABC");
    assert_eq!(q.sender.as_deref(), Some("111@s.whatsapp.net"));
    assert_eq!(q.preview, "the original");
    assert_eq!(q.chat, None);
    assert!(quote_of(&wa::Message::text("not a reply")).is_none());

    // Answered privately: it says which group the original is in.
    let mut context = wa::ContextInfo::default();
    context.stanza_id = Some("ABC".into());
    context.participant = Some("111@s.whatsapp.net".into());
    context.remote_jid = Some("123-456@g.us".into());
    let reply = wa::Message::text_with_context("a reply", context);
    assert_eq!(
        quote_of(&reply).unwrap().chat.as_deref(),
        Some("123-456@g.us")
    );
}

#[test]
fn empty_message_is_skipped() {
    assert!(matches!(classify(&wa::Message::default()), Content::Skip));
}

#[test]
fn admin_revoke_targets_the_original_author() {
    let by_admin = Target {
        id: "X".into(),
        by_sender: false,
        participant: Some("a@s.whatsapp.net".into()),
    };
    assert_eq!(
        by_admin.author(ME, true),
        ("a@s.whatsapp.net".into(), false)
    );
    // Deleting your own group message: the key names you, not "me".
    let own = Target {
        id: "X".into(),
        by_sender: true,
        participant: Some("me-jid@s.whatsapp.net".into()),
    };
    assert_eq!(own.author(ME, true), (ME.into(), true));
    let peer = Target {
        id: "X".into(),
        by_sender: true,
        participant: None,
    };
    assert_eq!(
        peer.author("b@s.whatsapp.net", false),
        ("b@s.whatsapp.net".into(), false)
    );
}
