//! What the user asks WhatsApp to do besides sending a message, and what is
//! put back when it can't be done.
use super::*;

/// Rebuild the chat settings from the server's snapshot. Its events arrive
/// through the normal handlers, even when the final integrity check fails.
/// Runs once per account: asking often gets a client refused.
pub(super) async fn resync_chat_state(client: Arc<Client>, done: UnboundedSender<bool>) {
    use whatsapp_rust::{AppStateResyncMode, WAPatchName};
    let collections = [
        WAPatchName::Regular,
        WAPatchName::RegularHigh,
        WAPatchName::RegularLow,
    ];
    let ok = match client
        .resync_app_state(collections, AppStateResyncMode::Snapshot)
        .await
    {
        Ok(report) if report.all_synced() => {
            log::info!("chat settings resynced");
            true
        }
        Ok(report) => {
            log::warn!("chat settings partly resynced: {report:?}");
            false
        }
        Err(e) => {
            log::warn!("could not resync chat settings: {e}");
            false
        }
    };
    let _ = done.send(ok);
}

/// Send read receipts (grouped by sender in groups) and sync the chat's read
/// state to the other devices. Respects the account's read-receipt setting.
/// Show as online or not.
pub(super) async fn send_presence(client: Arc<Client>, available: bool) {
    if available && !crate::plugins::allows(crate::plugins::Signal::Online).await {
        return;
    }
    let presence = client.presence();
    let result = if available {
        presence.set_available().await
    } else {
        presence.set_unavailable().await
    };
    match result {
        Ok(()) => log::debug!("shown as {}", if available { "online" } else { "away" }),
        Err(e) => log::debug!("presence not sent: {e}"),
    }
}

/// Show "typing…" in a chat, or stop.
pub(super) async fn send_typing(client: Arc<Client>, chat: String, on: bool) {
    let Ok(jid) = chat.parse::<Jid>() else {
        return;
    };
    if on && !crate::plugins::allows(crate::plugins::Signal::Typing(chat)).await {
        return;
    }
    let state = client.chatstate();
    let result = if on {
        state.send_composing(&jid).await
    } else {
        state.send_paused(&jid).await
    };
    match result {
        Ok(()) => log::debug!("typing {}", if on { "on" } else { "off" }),
        Err(e) => log::debug!("typing not sent: {e}"),
    }
}

pub(super) async fn send_read(client: Arc<Client>, chat: String, unread: Vec<(String, String)>) {
    let Ok(chat_jid) = chat.parse::<Jid>() else {
        return;
    };
    // Receipts in groups and Status name whose message was read.
    let is_group = chat_jid.server == Server::Group || chat == crate::store::STATUS;
    // Only the receipts others see can be held back; our own devices still
    // learn the chat was read.
    let receipts = crate::plugins::allows(crate::plugins::Signal::Read(chat.clone())).await;
    let unread = if receipts { unread } else { Vec::new() };
    let mut by_sender: std::collections::BTreeMap<String, Vec<String>> = Default::default();
    for (sender, id) in unread {
        by_sender.entry(sender).or_default().push(id);
    }
    for (sender, ids) in by_sender {
        let sender_jid = if is_group {
            match sender.parse::<Jid>() {
                Ok(j) => Some(j),
                Err(_) => continue,
            }
        } else {
            None
        };
        let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
        if let Err(e) = client
            .mark_as_read(&chat_jid, sender_jid.as_ref(), &ids)
            .await
        {
            log::warn!("could not send read receipts: {e}");
        }
    }
    if let Err(e) = client
        .chat_actions()
        .mark_chat_as_read(&chat_jid, true, None)
        .await
    {
        log::warn!("could not sync read state: {e}");
    }
}

pub(super) fn status_audience(store: &Store, client: &Client) -> Result<status::Audience, String> {
    let book = store.address_book().map_err(|e| e.to_string())?;
    let privacy = client.status().audience();
    status::audience(privacy.as_deref(), &book, |j| {
        store.canonical(&norm(j)).unwrap_or_else(|_| norm(j))
    })
}

/// The deletion goes to the same audience the post did, as worked out now.
pub(super) async fn delete_status(
    client: Arc<Client>,
    id: String,
    audience: status::Audience,
    done: UnboundedSender<Done>,
) {
    let recipients: Vec<Jid> = audience
        .recipients
        .iter()
        .filter_map(|j| j.parse().ok())
        .collect();
    let result = match MessageId::try_from(id.clone()) {
        Ok(target) => {
            let options =
                whatsapp_rust::StatusSendOptions::default().with_privacy(audience.privacy());
            client
                .status()
                .revoke(target, &recipients, options)
                .await
                .map_err(|e| e.to_string())
        }
        Err(e) => Err(e.to_string()),
    };
    let _ = done.send(match result {
        Ok(_) => Done::StatusDeleted(id),
        Err(e) => {
            log::warn!("could not delete a Status post: {e}");
            Done::Failed("Couldn't delete your Status post. Try again.".into())
        }
    });
}

pub(super) async fn post_status(
    client: Arc<Client>,
    text: String,
    file: Option<Box<crate::media::StatusFile>>,
    audience: status::Audience,
    done: UnboundedSender<Done>,
) {
    let recipients: Vec<Jid> = audience
        .recipients
        .iter()
        .filter_map(|j| j.parse().ok())
        .collect();
    let message = match file {
        None => status::text_post(&text),
        Some(file) => {
            let caption = (!text.is_empty()).then_some(text);
            match status::upload(&client, *file, caption).await {
                Ok(message) => message,
                Err(e) => {
                    log::warn!("could not upload a Status post: {e:#}");
                    let _ = done.send(Done::Failed(
                        "Couldn't upload your Status. Try again.".into(),
                    ));
                    return;
                }
            }
        }
    };
    // Looking up a large audience's devices can fail once and then work;
    // nothing is sent when it fails.
    let mut retried = false;
    let result = loop {
        let options = whatsapp_rust::StatusSendOptions::default().with_privacy(audience.privacy());
        match client
            .status()
            .send_raw(message.clone(), &recipients, options)
            .await
        {
            Err(e) if !retried && e.to_string().contains("bad-request") => {
                log::warn!("Status post refused, trying once more: {e}");
                retried = true;
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            }
            result => break result,
        }
    };
    let _ = done.send(match result {
        Ok(sent) => Done::Posted(Arc::new(message), sent.message_id.to_string()),
        Err(e) => {
            log::warn!("could not post to Status: {e}");
            Done::Failed("Couldn't post your Status. Try again.".into())
        }
    });
}

/// Fetch a group's members. Failures only mean mentions offer fewer names.
pub(super) async fn load_members(client: Arc<Client>, chat: String, done: UnboundedSender<Done>) {
    let result = async {
        let jid: Jid = chat.parse()?;
        let meta = client.groups().fetch_metadata(&jid).await?;
        anyhow::Ok(crate::store::GroupFacts {
            subject: meta.subject.clone().filter(|s| !s.trim().is_empty()),
            members: meta
                .participants
                .iter()
                .map(|p| (self::jid(&p.jid), p.participant_type.is_admin()))
                .collect(),
            description: meta.description.clone().filter(|d| !d.trim().is_empty()),
            created: meta.creation_time.and_then(|t| i64::try_from(t).ok()),
            creator: meta.creator.as_ref().map(self::jid),
            settings: Some((
                meta.ephemeral
                    .as_ref()
                    .and_then(|e| e.expiration)
                    .unwrap_or(0),
                meta.is_locked,
            )),
        })
    }
    .await;
    match result {
        Ok(facts) => {
            let _ = done.send(Done::Group(chat, facts));
        }
        Err(e) => log::warn!("could not load group members: {e:#}"),
    }
}

/// Do something to a group, then read it again so what's shown is current.
pub(super) async fn group_act(
    client: Arc<Client>,
    chat: String,
    act: GroupAct,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    use whatsapp_rust::{GroupDescription, GroupSubject};
    let result = async {
        let jid: Jid = chat.parse()?;
        let member = |m: &str| m.parse::<Jid>().map(|j| vec![j]);
        let groups = client.groups();
        let refused = |changes: Vec<whatsapp_rust::ParticipantChangeResponse>| match changes
            .iter()
            .find(|c| !c.is_ok())
        {
            Some(c) => Err(anyhow::anyhow!(
                "WhatsApp refused ({})",
                c.error
                    .as_deref()
                    .or(c.status.as_deref())
                    .unwrap_or("no reason")
            )),
            None => Ok(()),
        };
        match &act {
            GroupAct::Rename(name) => {
                groups
                    .set_subject(jid, GroupSubject::new(name.trim())?)
                    .await?
            }
            GroupAct::Describe(text) => {
                let text = text.trim();
                let description = (!text.is_empty())
                    .then(|| GroupDescription::new(text))
                    .transpose()?;
                groups
                    .set_description(
                        jid,
                        description,
                        whatsapp_rust::PreviousDescription::Resolve,
                    )
                    .await?
            }
            GroupAct::Add(m) => refused(groups.add_participants(jid, &member(m)?).await?)?,
            GroupAct::Remove(m) => refused(groups.remove_participants(jid, &member(m)?).await?)?,
            GroupAct::Promote(m) => refused(groups.promote_participants(jid, &member(m)?).await?)?,
            GroupAct::Demote(m) => refused(groups.demote_participants(jid, &member(m)?).await?)?,
            GroupAct::Leave => groups.leave(jid).await?,
            GroupAct::Invite(reset) => {
                let link = groups.get_invite_link(jid, *reset).await?;
                let link = if link.starts_with("https://") {
                    link
                } else {
                    format!("https://chat.whatsapp.com/{link}")
                };
                let _ = ui.unbounded_send(Update::Invite(chat.clone(), link));
            }
        }
        anyhow::Ok(())
    }
    .await;
    match result {
        Ok(()) if matches!(act, GroupAct::Leave) => {
            let _ = done.send(Done::Group(chat, Default::default()));
        }
        Ok(()) if matches!(act, GroupAct::Invite(_)) => {}
        Ok(()) => load_members(client, chat, done).await,
        Err(e) => {
            log::warn!("group change failed: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't change the group: {e}")));
        }
    }
}

pub(super) async fn create_group(
    client: Arc<Client>,
    name: String,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let options = whatsapp_rust::GroupCreateOptions::builder()
            .subject(name.trim())
            .build();
        let created = client.groups().create_group(options).await?;
        anyhow::Ok(self::jid(&created.metadata.id))
    }
    .await;
    match result {
        Ok(chat) => {
            let _ = done.send(Done::Joined(chat.clone()));
            load_members(client, chat.clone(), done).await;
            let _ = ui.unbounded_send(Update::Open(chat));
        }
        Err(e) => {
            log::warn!("could not create a group: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't create the group: {e}")));
        }
    }
}

pub(super) async fn join_group(
    client: Arc<Client>,
    link: String,
    ui: UiSender<Update>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let code = invite_code(&link).context("that isn't an invite link")?;
        anyhow::Ok(client.groups().join_with_invite_code(code).await?)
    }
    .await;
    match result {
        Ok(whatsapp_rust::JoinGroupResult::Joined(jid)) => {
            let chat = self::jid(&jid);
            let _ = done.send(Done::Joined(chat.clone()));
            load_members(client, chat.clone(), done).await;
            let _ = ui.unbounded_send(Update::Open(chat));
        }
        Ok(_) => {
            let _ = ui.unbounded_send(Update::Problem(
                "Asked to join: an admin has to approve it.".into(),
            ));
        }
        Err(e) => {
            log::warn!("could not join a group: {e:#}");
            let _ = done.send(Done::Failed(format!("Couldn't join the group: {e}")));
        }
    }
}

/// The chat and sender of a stored message, as WhatsApp addresses them.
pub(super) fn addressing(t: &MessageTarget) -> Result<(Jid, Option<Jid>, MessageId)> {
    let chat: Jid = t.chat_jid.parse()?;
    let sender = if chat.server == Server::Group && !t.from_me {
        Some(t.sender_jid.parse()?)
    } else {
        None
    };
    Ok((chat, sender, MessageId::try_from(t.msg_id.clone())?))
}

/// Send our reaction; if WhatsApp doesn't take it, ask for it to be undone.
pub(super) async fn send_reaction(
    client: Arc<Client>,
    target: MessageTarget,
    emoji: String,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client.send_reaction(&message, &emoji).await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not send a reaction: {e:#}");
        let _ = done.send(Done::Unreacted(target));
    }
}

pub(super) async fn send_edit(
    client: Arc<Client>,
    target: MessageTarget,
    text: String,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, _, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, None, true)?;
        let mut content = wa::Message::default();
        content.conversation = Some(text.clone());
        client
            .edit_message(whatsapp_rust::EditRequest::new(message, content))
            .await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Edited(target, text),
        Err(e) => {
            log::warn!("could not edit a message: {e:#}");
            Done::Failed(format!("Couldn't edit the message: {e}"))
        }
    });
}

pub(super) async fn send_revoke(
    client: Arc<Client>,
    target: MessageTarget,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client.revoke_message(&message).await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Revoked(target),
        Err(e) => {
            log::warn!("could not delete a message for everyone: {e:#}");
            Done::Failed(format!("Couldn't delete the message for everyone: {e}"))
        }
    });
}

/// Star or unstar on our other devices, through app state like the phone.
pub(super) async fn sync_star(
    client: Arc<Client>,
    target: MessageTarget,
    starred: bool,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        let actions = client.chat_actions();
        if starred {
            actions.star_message(&message).await?;
        } else {
            actions.unstar_message(&message).await?;
        }
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not sync a star: {e:#}");
        let _ = done.send(Done::Starred(target, !starred));
        let _ = done.send(Done::Failed(format!("Couldn't star the message: {e}")));
    }
}

/// Pin or unpin a message for everyone in the chat.
pub(super) async fn send_pin(
    client: Arc<Client>,
    target: MessageTarget,
    secs: Option<u32>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        match secs {
            Some(secs) => client.pin_message(&message, pin_duration(secs)).await?,
            None => client.unpin_message(&message).await?,
        };
        anyhow::Ok(())
    }
    .await;
    let now = chrono::Utc::now();
    let _ = done.send(match result {
        Ok(()) => Done::Pinned(
            target,
            now.timestamp_millis(),
            secs.map(|s| now.timestamp() + i64::from(s)),
        ),
        Err(e) => {
            log::warn!("could not pin a message: {e:#}");
            Done::Failed(format!("Couldn't pin the message: {e}"))
        }
    });
}

/// What a change to a chat may have to put back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatState {
    Pinned(bool),
    Archived(bool),
    Muted(i64),
    Read,
    Favorite(bool),
}

/// Store a change to a chat before WhatsApp has taken it, so it shows at
/// once. Returns what to put back if it isn't taken. Clearing and deleting
/// can't be put back, so they wait.
pub(super) fn change_chat(
    w: &Writer<'_>,
    chat: &str,
    action: ChatAction,
) -> Result<Option<ChatState>> {
    let flags = w.chat_flags(chat)?;
    let before = match action {
        ChatAction::Pin(on) => {
            w.upsert_chat(chat, None, None, Some(on), None)?;
            ChatState::Pinned(flags.pinned)
        }
        ChatAction::Archive(on) => {
            w.upsert_chat(chat, None, None, None, Some(on))?;
            ChatState::Archived(flags.archived)
        }
        ChatAction::Mute(until) => {
            w.set_muted(chat, until)?;
            ChatState::Muted(flags.muted_until)
        }
        ChatAction::MarkUnread => {
            w.set_read(chat, false)?;
            if flags.unread > 0 {
                return Ok(None);
            }
            ChatState::Read
        }
        ChatAction::Favorite(on) => {
            w.set_favorites(&w.favorites_with(chat, on)?)?;
            ChatState::Favorite(flags.favorite)
        }
        ChatAction::Clear | ChatAction::Delete => return Ok(None),
    };
    Ok(Some(before))
}

pub(super) fn restore_chat(w: &Writer<'_>, chat: &str, before: ChatState) -> Result<()> {
    match before {
        ChatState::Pinned(on) => w.upsert_chat(chat, None, None, Some(on), None),
        ChatState::Archived(on) => w.upsert_chat(chat, None, None, None, Some(on)),
        ChatState::Muted(until) => w.set_muted(chat, until),
        ChatState::Read => w.set_read(chat, true),
        ChatState::Favorite(on) => w.set_favorites(&w.favorites_with(chat, on)?),
    }
}

pub(super) async fn chat_action(
    client: Arc<Client>,
    chat: String,
    action: ChatAction,
    last: Option<MessageTarget>,
    favorites: Vec<String>,
    before: Option<ChatState>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let jid: Jid = chat.parse()?;
        // How far the action reaches: up to the newest message we have.
        let range = match &last {
            Some(t) => {
                let (c, sender, id) = addressing(t)?;
                let message = whatsapp_rust::MessageRef::new(&c, id, sender.as_ref(), t.from_me)?;
                Some(whatsapp_rust::message_range(t.ts, None, [(message, t.ts)]))
            }
            None => None,
        };
        let actions = client.chat_actions();
        let keep = whatsapp_rust::ClearChatOptions::default();
        match action {
            ChatAction::Pin(true) => actions.pin_chat(&jid).await?,
            ChatAction::Pin(false) => actions.unpin_chat(&jid).await?,
            ChatAction::Mute(0) => actions.unmute_chat(&jid).await?,
            ChatAction::Mute(-1) => actions.mute_chat(&jid).await?,
            ChatAction::Mute(until) => actions.mute_chat_until(&jid, until).await?,
            ChatAction::Archive(true) => actions.archive_chat(&jid, range).await?,
            ChatAction::Archive(false) => actions.unarchive_chat(&jid, range).await?,
            ChatAction::MarkUnread => actions.mark_chat_as_read(&jid, false, range).await?,
            // Starred messages and downloaded files stay, as the phone's
            // default.
            ChatAction::Clear => actions.clear_chat_with_options(&jid, keep, range).await?,
            ChatAction::Delete => actions.delete_chat(&jid, false, range).await?,
            // One list for the whole account: every change sends all of it.
            ChatAction::Favorite(_) => {
                let mut value = wa::SyncActionValue::default();
                let mut list = wa::sync_action_value::FavoritesAction::default();
                list.favorites = favorites
                    .into_iter()
                    .map(|id| {
                        let mut favorite =
                            wa::sync_action_value::favorites_action::Favorite::default();
                        favorite.id = Some(id);
                        favorite
                    })
                    .collect();
                value.favorites_action = Some(list).into();
                value.timestamp = Some(chrono::Utc::now().timestamp_millis());
                client
                    .send_app_state_action(
                        &whatsapp_rust::wacore::appstate::schemas::FAVORITES,
                        &[],
                        &value,
                    )
                    .await?;
            }
        }
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => {
            // Up to the newest message the range named, or everything.
            let upto = last.map_or_else(|| chrono::Utc::now().timestamp(), |t| t.ts);
            match action {
                ChatAction::Clear => Done::Cleared(chat, upto, false),
                ChatAction::Delete => Done::Cleared(chat, upto, true),
                // Already stored.
                _ => return,
            }
        }
        Err(e) => {
            log::warn!("chat action {action:?} failed: {e:#}");
            if let Some(before) = before {
                let _ = done.send(Done::ChatRestored(chat, before));
            }
            Done::Failed(format!("Couldn't change the chat: {e}"))
        }
    });
}

pub(super) async fn sync_delete_for_me(client: Arc<Client>, target: MessageTarget) {
    let result = async {
        let (chat, sender, id) = addressing(&target)?;
        let message = whatsapp_rust::MessageRef::new(&chat, id, sender.as_ref(), target.from_me)?;
        client
            .chat_actions()
            .delete_message_for_me(&message, true, Some(target.ts))
            .await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(e) = result {
        log::warn!("could not sync a delete-for-me: {e:#}");
    }
}

pub(super) async fn create_poll(
    client: Arc<Client>,
    chat: String,
    question: String,
    options: Vec<String>,
    multiple: bool,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let to: Jid = chat.parse()?;
        let created = client
            .polls()
            .create(to, &question, &options, if multiple { 0 } else { 1 })
            .await?;
        let sent = created.send_result();
        // Keep the secret with our copy: opening votes needs it.
        let mut message = (*sent.message).clone();
        let context = message.message_context_info.get_or_insert_default();
        if context.message_secret.is_none() {
            context.message_secret = Some(created.secret().as_bytes().to_vec());
        }
        anyhow::Ok((Arc::new(message), sent.message_id.as_str().to_owned()))
    }
    .await;
    let _ = done.send(match result {
        Ok((message, id)) => Done::PollSent(chat, message, id),
        Err(e) => {
            log::warn!("could not create a poll: {e:#}");
            Done::Failed(format!("Couldn't send the poll: {e}"))
        }
    });
}

pub(super) async fn send_vote(
    client: Arc<Client>,
    target: MessageTarget,
    poll: PollSource,
    choices: Vec<usize>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&poll.raw)
            .context("stored poll is unreadable")?;
        let options = poll_options(&message).context("not a poll")?;
        let secret = message
            .message_context_info
            .as_option()
            .and_then(|c| c.message_secret.clone())
            .context("poll has no secret")?;
        let own = client.pn().context("own id unknown")?;
        let creator: Jid = if poll.from_me {
            own
        } else {
            poll.creator.parse()?
        };
        let names: Vec<String> = choices
            .iter()
            .filter_map(|&ix| options.get(ix).cloned())
            .collect();
        client
            .polls()
            .vote_raw(
                target.chat_jid.parse::<Jid>()?,
                &target.msg_id,
                &creator,
                &secret,
                &names,
            )
            .await?;
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Voted(
            PendingVote {
                chat_jid: target.chat_jid,
                poll_id: target.msg_id,
                voter: ME.to_owned(),
                ts_ms: chrono::Utc::now().timestamp_millis(),
                payload: Vec::new(),
                iv: Vec::new(),
            },
            choices,
        ),
        Err(e) => {
            log::warn!("could not vote: {e:#}");
            Done::Failed(format!("Couldn't send your vote: {e}"))
        }
    });
}

/// Decrypt the votes whose polls are now known, each on its own task.
pub(super) fn open_votes(
    store: &mut Store,
    client: &Arc<Client>,
    done: &UnboundedSender<Done>,
) -> Result<()> {
    for (vote, poll) in store.write(|w| w.take_poll_votes())? {
        tokio::spawn(open_vote(client.clone(), vote, poll, done.clone()));
    }
    Ok(())
}

pub(super) async fn open_vote(
    client: Arc<Client>,
    vote: PendingVote,
    poll: PollSource,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let message = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&poll.raw)
            .context("stored poll is unreadable")?;
        let options = poll_options(&message).context("not a poll")?;
        let secret = message
            .message_context_info
            .as_option()
            .and_then(|c| c.message_secret.clone())
            .context("poll has no secret")?;
        let own = client.pn().context("own id unknown")?;
        let creator: Jid = if poll.from_me {
            own.clone()
        } else {
            poll.creator.parse()?
        };
        let voter: Jid = if vote.voter == ME {
            own
        } else {
            vote.voter.parse()?
        };
        let hashes = client
            .polls()
            .decrypt_vote_raw(
                whatsapp_rust::PollVoteCiphertext {
                    enc_payload: &vote.payload,
                    enc_iv: &vote.iv,
                },
                &secret,
                &vote.poll_id,
                &creator,
                &voter,
            )
            .await?;
        anyhow::Ok(chosen(&options, &hashes))
    }
    .await;
    match result {
        Ok(choices) => {
            let _ = done.send(Done::Voted(vote, choices));
        }
        Err(e) => log::warn!("could not open a poll vote: {e:#}"),
    }
}
