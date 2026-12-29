//! What becomes of an event: the rules for what is stored, changed or told,
//! by what `protocol` made of it.
use super::*;

/// A message stored for the first time that arrived live: from someone
/// else, or from our phone.
pub(super) struct Fresh {
    pub(super) from_me: bool,
    pub(super) once: Option<(MediaKey, Box<wa::Message>)>,
    pub(super) chat: String,
    pub(super) sender: String,
    pub(super) id: String,
    pub(super) ts: i64,
    pub(super) kind: Kind,
    pub(super) body: Option<String>,
    /// Not a message but someone's new reaction to the message `id`.
    pub(super) reaction: Option<String>,
}

pub(super) fn on_event(
    event: &Event,
    store: &mut Store,
    ui: &UiSender<Update>,
    files: &mut files::Files,
) -> Result<Option<End>> {
    let link = |l: Link| {
        let _ = ui.unbounded_send(Update::Link(l));
    };
    let changed = || {
        let _ = ui.unbounded_send(Update::DataChanged);
    };
    match event {
        Event::PairingQrCode(qr) => link(Link::Pairing {
            qr: Some(qr.code.clone()),
        }),
        Event::PairSuccess(_) => link(Link::Starting),
        Event::Connected(_) => link(Link::Online),
        Event::Disconnected(_) => link(Link::Offline),
        Event::LoggedOut(_) => return Ok(Some(End::LoggedOut)),
        Event::Messages(batch) => {
            let fresh = store.write(|w| {
                let mut fresh = Vec::new();
                for m in batch.messages.iter() {
                    fresh.extend(ingest_live(w, &m.message, &m.info)?);
                }
                Ok(fresh)
            })?;
            changed();
            let mut notices = Vec::new();
            for f in fresh {
                if let Some(emoji) = &f.reaction {
                    notices.extend(store.reaction_notice(&f.chat, &f.id, &f.sender, emoji)?);
                    continue;
                }
                // Status posts tell only the notifications, and only while
                // they are still up.
                if f.chat == crate::store::STATUS {
                    if !f.from_me && chrono::Utc::now().timestamp() - f.ts < 86_400 {
                        notices.extend(store.status_notice(&f.sender, &f.id)?);
                    }
                    continue;
                }
                // Keep intentional deletion events for plugins, but never
                // announce a superseded original from the same batch.
                if batch.messages.len() > 1
                    && f.kind != Kind::Deleted
                    && !store.matches_message(&f.chat, &f.sender, &f.id, f.kind)?
                {
                    continue;
                }
                if let Some((key, message)) = f.once {
                    files.remember(key, message);
                }
                // A deletion is only for plugins: nothing new to announce.
                // Nor for what the phone has read while we were away.
                if !f.from_me
                    && f.kind != Kind::Deleted
                    && !store.write(|w| w.is_read(&f.chat, f.ts))?
                {
                    notices.extend(store.notice(&f.chat, &f.sender, f.kind, f.body.as_deref())?);
                }
                // View-once content never reaches plugins.
                if f.kind != Kind::ViewOnce {
                    crate::plugins::request(crate::plugins::Request::Message(
                        crate::plugins::NewMessage {
                            chat_name: store.chat_name(&f.chat)?,
                            sender_name: if f.from_me {
                                "You".to_owned()
                            } else {
                                store.chat_name(&f.sender)?
                            },
                            chat: f.chat,
                            sender: f.sender,
                            from_me: f.from_me,
                            id: f.id,
                            ts: f.ts,
                            kind: f.kind.as_str().to_owned(),
                            text: f.body,
                        },
                    ));
                }
            }
            if !notices.is_empty() {
                let _ = ui.unbounded_send(Update::Notify(notices));
            }
        }
        Event::DeleteMessageForMeUpdate(d) => {
            let chat = jid(&d.chat_jid);
            let sender = d
                .participant_jid
                .as_ref()
                .map(jid)
                .unwrap_or_else(|| chat.clone());
            store.write(|w| w.hide(&chat, &sender, d.from_me, &d.message_id))?;
            changed();
        }
        Event::StarUpdate(s) => {
            let starred = s.action.starred.unwrap_or(false);
            store.write(|w| w.set_starred(&jid(&s.chat_jid), &s.message_id, starred))?;
            changed();
        }
        Event::MuteUpdate(m) => {
            let until = match (m.action.muted, m.action.mute_end_timestamp) {
                (Some(true), Some(t)) if t != 0 => t,
                (Some(true), _) => -1,
                _ => 0,
            };
            store.write(|w| w.set_muted(&jid(&m.jid), until))?;
        }
        // Ours, from the phone or another device: the chat was read there.
        // Nothing is sent back.
        Event::Receipt(r)
            if r.source.is_from_me
                && matches!(
                    r.r#type,
                    ReceiptType::Read
                        | ReceiptType::ReadSelf
                        | ReceiptType::Played
                        | ReceiptType::PlayedSelf
                ) =>
        {
            let chat = jid(&r.source.chat);
            if matches!(r.r#type, ReceiptType::Played | ReceiptType::PlayedSelf) {
                for id in &r.message_ids {
                    files.forget(&chat, id.as_ref());
                }
            }
            // Status is seen one post at a time, not up to a point.
            if !crate::store::is_update(&chat) {
                let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
                store.write(|w| w.read_elsewhere(&chat, &ids, r.timestamp.as_secs()))?;
                changed();
            }
        }
        Event::Receipt(r) => {
            let status = match r.r#type {
                ReceiptType::Delivered => Status::Delivered,
                ReceiptType::Read => Status::Read,
                ReceiptType::Played => Status::Played,
                _ => return Ok(None),
            };
            if r.source.is_from_me {
                return Ok(None);
            }
            if r.source.is_group || r.source.chat.server == Server::Group {
                // Each member's receipt: ticks move once everyone's are in.
                let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
                let ts = r.timestamp.as_secs();
                store.write(|w| {
                    w.member_receipt(
                        &jid(&r.source.chat),
                        &ids,
                        &jid(&r.source.sender),
                        status,
                        ts,
                    )
                })?;
                changed();
                return Ok(None);
            }
            let ids: Vec<String> = r.message_ids.iter().map(|id| id.to_string()).collect();
            store.write(|w| {
                w.peer_receipt(&jid(&r.source.chat), &ids, status, r.timestamp.as_secs())
            })?;
            changed();
        }
        Event::HistorySync(lazy) => {
            if let Some(history) = lazy.get() {
                store.import(|w| ingest_history(w, history))?;
                let _ = ui.unbounded_send(Update::HistoryStored);
                changed();
            }
        }
        Event::ContactUpdate(c) => {
            store.write(|w| {
                let a = &c.action;
                if let (Some(lid), Some(pn)) = (a.lid_jid.as_deref(), a.pn_jid.as_deref()) {
                    w.add_alias(&norm(lid), &norm(pn))?;
                }
                let name = a.full_name.as_deref().or(a.first_name.as_deref());
                w.set_contact(&jid(&c.jid), name, None)
            })?;
            changed();
        }
        Event::PinUpdate(p) => {
            store.write(|w| w.upsert_chat(&jid(&p.jid), None, None, p.action.pinned, None))?;
            changed();
        }
        Event::ArchiveUpdate(a) => {
            store.write(|w| w.upsert_chat(&jid(&a.jid), None, None, None, a.action.archived))?;
            changed();
        }
        Event::ClearChatUpdate(c) => {
            if let Some(upto) = cleared_upto(&c.action.message_range, c.action_timestamp) {
                store.write(|w| w.clear_chat(&jid(&c.jid), upto, false))?;
                changed();
            }
        }
        Event::DeleteChatUpdate(d) => {
            if let Some(upto) = cleared_upto(&d.action.message_range, d.action_timestamp) {
                store.write(|w| w.clear_chat(&jid(&d.jid), upto, true))?;
                changed();
            }
        }
        Event::FavoritesUpdate(f) => {
            let ids: Vec<String> = f
                .action
                .favorites
                .iter()
                .filter_map(|f| f.id.as_deref().map(norm))
                .collect();
            store.write(|w| w.set_favorites(&ids))?;
            changed();
        }
        Event::MarkChatAsReadUpdate(m) => {
            // A full sync replays old marks: each only reaches as far as it
            // did when it was made.
            let made = m.action_timestamp.map(|t| t.as_secs());
            let chat = jid(&m.jid);
            match m.action.read {
                Some(true) => {
                    if let Some(upto) = cleared_upto(&m.action.message_range, m.action_timestamp) {
                        store.write(|w| w.read_upto(&chat, upto, made.unwrap_or(upto)))?;
                        changed();
                    }
                }
                Some(false) => {
                    if let Some(at) = made {
                        store.write(|w| w.marked_unread(&chat, at))?;
                        changed();
                    }
                }
                None => {}
            }
        }
        Event::ServerAck(a) if a.class.as_deref() == Some("message") => {
            if let Some(code) = &a.error {
                log::warn!("server rejected a message (code {code})");
            }
            if store.write(|w| w.server_ack(&a.id, a.error.is_none()))? {
                let _ = ui.unbounded_send(Update::Sent);
            }
            changed();
        }
        // Whether to say so is a setting, which the window knows.
        Event::IdentityChange(c) => {
            let _ = ui.unbounded_send(Update::SecurityChanged(
                jid(&c.user),
                c.lid_user.as_ref().map(jid),
            ));
        }
        Event::UserStatusMuteUpdate(m) => {
            store.write(|w| w.set_status_muted(&jid(&m.jid), m.muted))?;
        }
        _ => {}
    }
    Ok(None)
}

/// Same as [`jid`] for jids that arrive as strings.
/// How far a clear, delete or read from another device reaches (unix seconds):
/// the newest message it names, else when it was made. Never a guess, so
/// an old one replayed by a full sync can't take newer messages.
pub(super) fn cleared_upto(
    range: &whatsapp_rust::waproto::protobuf::MessageField<
        wa::sync_action_value::SyncActionMessageRange,
    >,
    made: Option<whatsapp_rust::wacore::time::Timestamp>,
) -> Option<i64> {
    range
        .as_option()
        .and_then(|r| r.last_message_timestamp)
        .or_else(|| made.map(|t| t.as_secs()))
}

/// Chats wasabi doesn't keep: broadcast lists, which reach people as
/// ordinary chats. Status and Channels are kept, see [`crate::store::is_update`].
pub(super) fn hidden_chat(chat: &str) -> bool {
    chat.ends_with("@broadcast") && chat != crate::store::STATUS
}

pub(super) fn ingest_live(
    w: &Writer<'_>,
    message: &wa::Message,
    info: &MessageInfo,
) -> Result<Option<Fresh>> {
    let src = &info.source;
    let chat = jid(&src.chat);
    if hidden_chat(&chat) {
        return Ok(None);
    }
    // The SDK tells us when a linked id and a phone number are the same person.
    for (a, b) in [
        (&Some(src.sender.clone()), &src.sender_alt),
        (&Some(src.chat.clone()), &src.recipient_alt),
    ] {
        if let (Some(a), Some(b)) = (a, b) {
            if a.is_lid() && b.is_pn() {
                w.add_alias(&jid(a), &jid(b))?;
            } else if a.is_pn() && b.is_lid() {
                w.add_alias(&jid(b), &jid(a))?;
            }
        }
    }
    let sender = if src.is_from_me {
        ME.to_owned()
    } else if chat.ends_with("@newsletter") {
        // Posts come from the channel itself, as when fetched.
        chat.clone()
    } else {
        jid(&src.sender)
    };
    if !src.is_from_me && !info.push_name.is_empty() {
        w.set_contact(&sender, None, Some(&info.push_name))?;
    }
    contact::note_timer(w, &chat, message)?;
    let fresh = apply_content(
        w,
        &chat,
        &sender,
        src.is_from_me,
        info.id.as_ref(),
        info.timestamp.as_secs(),
        message,
        if src.is_from_me {
            Status::Sent
        } else {
            Status::Delivered
        },
        true,
    )?;
    // Channel posts don't notify and don't reach plugins. Status only tells
    // of new posts, for the notification.
    Ok(fresh.filter(|f| {
        !crate::store::is_update(&chat)
            || (chat == crate::store::STATUS && f.kind != Kind::Deleted && f.reaction.is_none())
    }))
}

pub(super) fn ingest_history(w: &Writer<'_>, h: &wa::HistorySync) -> Result<()> {
    for m in &h.phone_number_to_lid_mappings {
        if let (Some(pn), Some(lid)) = (m.pn_jid.as_deref(), m.lid_jid.as_deref()) {
            w.add_alias(&norm(lid), &norm(pn))?;
        }
    }
    for p in &h.pushnames {
        if let Some(id) = p.id.as_deref() {
            w.set_contact(&norm(id), None, p.pushname.as_deref())?;
        }
    }
    for conv in &h.conversations {
        let chat = norm(&conv.id);
        if hidden_chat(&chat) {
            continue;
        }
        // Older pages must not undo current mute, archive or unread state.
        if h.sync_type != wa::history_sync::HistorySyncType::OnDemand {
            let newest = conv
                .messages
                .iter()
                .filter_map(|m| m.message.as_option()?.message_timestamp)
                .max()
                .or(conv.conversation_timestamp)
                .map_or(i64::MAX, |t| t as i64);
            let unread = conv
                .unread_count
                .map(|n| w.history_unread(&chat, n, newest))
                .transpose()?;
            w.upsert_chat(
                &chat,
                conv.name.as_deref(),
                unread,
                conv.pinned.map(|p| p > 0),
                conv.archived,
            )?;
            if let Some(secs) = conv.ephemeral_expiration {
                w.set_timer(&chat, secs)?;
            }
        }
        for hm in &conv.messages {
            let Some(info) = hm.message.as_option() else {
                continue;
            };
            let Some(key) = info.key.as_option() else {
                continue;
            };
            let (Some(id), Some(message)) = (key.id.as_deref(), info.message.as_option()) else {
                continue;
            };
            let from_me = key.from_me.unwrap_or(false);
            let sender = if from_me {
                ME.to_owned()
            } else {
                info.participant
                    .as_deref()
                    .or(key.participant.as_deref())
                    .map(norm)
                    .unwrap_or_else(|| chat.clone())
            };
            if !from_me && let Some(name) = info.push_name.as_deref() {
                w.set_contact(&sender, None, Some(name))?;
            }
            let ts = info.message_timestamp.unwrap_or(0) as i64;
            // Before the message, which may be past its time.
            if let Some(kept) = info.keep_in_chat.as_option()
                && let Some(keep) = expiry::keeps(kept.keep_type)
            {
                let at = kept.server_timestamp_ms.or(kept.client_timestamp_ms);
                w.keep(&chat, id, keep, at.unwrap_or(ts * 1000))?;
            }
            apply_content(
                w,
                &chat,
                &sender,
                from_me,
                id,
                ts,
                message,
                history_status(info),
                false,
            )?;
            if info.starred == Some(true) {
                w.set_starred(&chat, id, true)?;
            }
            // Who in the group has it, as the phone knew at the time.
            if from_me && chat.ends_with("@g.us") {
                for r in &info.user_receipt {
                    let ids = [id.to_owned()];
                    let member = norm(&r.user_jid);
                    for (status, ts) in [
                        (Status::Delivered, r.receipt_timestamp),
                        (Status::Read, r.read_timestamp),
                        (Status::Played, r.played_timestamp),
                    ] {
                        if let Some(ts) = ts.filter(|&ts| ts > 0) {
                            w.member_receipt(&chat, &ids, &member, status, ts)?;
                        }
                    }
                }
            }
            // Votes on this poll as of the sync, already decrypted.
            if !info.poll_updates.is_empty()
                && let Some(options) = poll_options(message)
            {
                for u in &info.poll_updates {
                    let Some(vk) = u.poll_update_message_key.as_option() else {
                        continue;
                    };
                    let voter = match vk.participant.as_deref() {
                        _ if vk.from_me.unwrap_or(false) => ME.to_owned(),
                        Some(p) => norm(p),
                        None => chat.clone(),
                    };
                    let hashes = u
                        .vote
                        .as_option()
                        .map(|v| v.selected_options.clone())
                        .unwrap_or_default();
                    w.poll_vote(
                        &chat,
                        id,
                        &voter,
                        u.sender_timestamp_ms.unwrap_or(ts * 1000),
                        &chosen(&options, &hashes),
                    )?;
                }
            }
            // Reactions to this message, from anyone, as of the sync.
            for r in &info.reactions {
                let Some(rk) = r.key.as_option() else {
                    continue;
                };
                let reactor_is_me = rk.from_me.unwrap_or(false);
                let reactor = match rk.participant.as_deref() {
                    _ if reactor_is_me => ME.to_owned(),
                    Some(p) => norm(p),
                    None => chat.clone(),
                };
                w.react(
                    &chat,
                    id,
                    &reactor,
                    reactor_is_me,
                    r.text.as_deref().unwrap_or(""),
                    r.sender_timestamp_ms.unwrap_or(ts * 1000),
                )?;
            }
        }
        // The snapshot's count may be older than a read we already know of.
        w.clamp_unread(&w.resolve(&chat)?)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_content(
    w: &Writer<'_>,
    chat: &str,
    sender: &str,
    from_me: bool,
    msg_id: &str,
    ts: i64,
    message: &wa::Message,
    status: Status,
    live: bool,
) -> Result<Option<Fresh>> {
    match classify(message) {
        Content::Show(kind, mut body) => {
            // A call of ours that nobody took reads differently from one
            // we missed.
            if kind == Kind::Call
                && from_me
                && let Some(log) = message.call_log_messsage.as_option()
            {
                body = Some(call_line(log, true));
            }
            let new = w.insert_message(&NewMessage {
                chat_jid: chat.to_owned(),
                sender_jid: sender.to_owned(),
                msg_id: msg_id.to_owned(),
                from_me,
                ts,
                kind,
                body: body.clone(),
                status,
                count_unread: live,
                quote: (kind != Kind::ViewOnce)
                    .then(|| quote_of(message))
                    .flatten(),
                forwarded: {
                    use whatsapp_rust::wacore::proto_helpers::MessageExt;
                    message.is_forwarded()
                },
                raw: stored_bytes(message),
            })?;
            if kind == Kind::Poll
                && let Some((options, selectable)) = poll_def(message)
            {
                w.set_poll_options(chat, msg_id, &options, selectable)?;
            }
            if new && live {
                let once = if kind == Kind::ViewOnce {
                    w.once_key(chat, sender, msg_id)?
                        .map(|key| (key, Box::new(message.clone())))
                } else {
                    None
                };
                return Ok(Some(Fresh {
                    from_me,
                    once,
                    chat: w.resolve(chat)?,
                    sender: w.resolve(sender)?,
                    id: msg_id.to_owned(),
                    ts,
                    kind,
                    body,
                    reaction: None,
                }));
            }
        }
        Content::Revoke(target) => {
            // Admins can delete someone else's message: the key names the author.
            let (author, author_is_me) = target.author(sender, from_me);
            let author_is_me = author_is_me || w.is_me(&author)?;
            // What it said, read before it goes, for plugins: only when
            // someone else deletes it while we're here to see.
            let was = if live && !from_me {
                w.revocable(chat, &author, author_is_me, &target.id)?
            } else {
                None
            };
            w.revoke(chat, &author, author_is_me, &target.id)?;
            if let Some((ts, body)) = was {
                return Ok(Some(Fresh {
                    from_me: author_is_me,
                    once: None,
                    chat: w.resolve(chat)?,
                    sender: if author_is_me {
                        ME.to_owned()
                    } else {
                        w.resolve(&author)?
                    },
                    id: target.id,
                    ts,
                    kind: Kind::Deleted,
                    body,
                    reaction: None,
                }));
            }
        }
        Content::Edit {
            target,
            body,
            ts_ms,
        } => {
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            let (author, author_is_me) = target.author(sender, from_me);
            w.edit(chat, &author, author_is_me, &target.id, &body, ts_ms)?;
        }
        Content::Pin { id, secs, ts_ms } => {
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            let until = secs.map(|s| ts_ms / 1000 + i64::from(s));
            w.set_pin(chat, &id, ts_ms, until)?;
        }
        Content::Keep { id, keep, ts_ms } => {
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            w.keep(chat, &id, keep, ts_ms)?;
        }
        Content::React { id, emoji, ts_ms } => {
            // Reactions without a time sort by when the message was sent.
            let ts_ms = if ts_ms > 0 { ts_ms } else { ts * 1000 };
            let new = w.react(chat, &id, sender, from_me, &emoji, ts_ms)?;
            if new && live && !from_me {
                return Ok(Some(Fresh {
                    from_me,
                    once: None,
                    chat: w.resolve(chat)?,
                    sender: w.resolve(sender)?,
                    id,
                    ts,
                    kind: Kind::Text,
                    body: None,
                    reaction: Some(emoji),
                }));
            }
        }
        Content::Vote {
            poll_id,
            payload,
            iv,
            ts_ms,
        } => {
            // Opened later, once the poll is known: see open_votes.
            w.pend_poll_vote(&PendingVote {
                chat_jid: chat.to_owned(),
                poll_id,
                voter: if from_me {
                    ME.to_owned()
                } else {
                    sender.to_owned()
                },
                ts_ms: if ts_ms > 0 { ts_ms } else { ts * 1000 },
                payload,
                iv,
            })?;
        }
        Content::Skip => {}
    }
    Ok(None)
}
