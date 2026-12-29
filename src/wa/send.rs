//! Messages on their way out, one after another, in the order written.
use super::*;

/// A task that sends outbox messages one at a time, in order, so a slow send
/// never holds up incoming events.
pub(super) fn start_sender(
    client: Arc<Client>,
    steps: UnboundedSender<upload::Step>,
) -> (UnboundedSender<Outgoing>, UnboundedReceiver<String>) {
    let (queue_tx, mut queue) = unbounded_channel::<Outgoing>();
    let (failed, failures) = unbounded_channel();
    tokio::spawn(async move {
        // End the current upload and discard queued work on logout.
        tokio::select! {
            biased;
            _ = failed.closed() => {}
            _ = async {
                while let Some(m) = queue.recv().await {
                    if send_one(&client, &m, &steps).await.is_err()
                        && failed.send(m.msg_id).is_err()
                    {
                        break;
                    }
                }
            } => {}
        }
    });
    (queue_tx, failures)
}

pub(super) async fn send_one(
    client: &Client,
    m: &Outgoing,
    steps: &UnboundedSender<upload::Step>,
) -> Result<()> {
    let to: Jid = m.chat_jid.parse().context("bad chat address")?;
    let id = MessageId::try_from(m.msg_id.clone()).context("bad message id")?;
    let message = if let Some(raw) = &m.media {
        upload::prepare(client, m, raw, steps).await?
    } else if let Some(stored) = m.response.as_deref().and_then(stored_ready) {
        if interactive::is_response(&stored) {
            answer(client, &to, m, stored)?
        } else {
            stored
        }
    } else {
        match (&m.forward, &m.quote) {
            (Some(ForwardBody::Raw(raw)), _) => {
                use whatsapp_rust::wacore::proto_helpers::MessageExt;
                let original = <wa::Message as waproto::protobuf::Message>::decode_from_slice(raw)
                    .context("stored message is unreadable")?;
                anyhow::ensure!(!contains_once(&original), "cannot forward view-once media");
                // An answer means nothing elsewhere: forward its text.
                if interactive::is_response(original.get_base_message()) {
                    forwarded_text(&m.body)
                } else {
                    original.prepare_for_forward()
                }
            }
            (Some(ForwardBody::Text), _) => forwarded_text(&m.body),
            (None, None) if m.mentions.is_empty() => {
                let mut message = wa::Message::default();
                message.conversation = Some(m.body.clone());
                message
            }
            (None, None) => {
                use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
                let mut context = wa::ContextInfo::default();
                context.mentioned_jid = m.mentions.clone();
                wa::Message::text_with_context(m.body.clone(), context)
            }
            (None, Some(q)) => {
                use whatsapp_rust::wacore::proto_helpers::MessageBuilderExt;
                let context = quoting(client, &to, q, &m.mentions)?;
                wa::Message::text_with_context(m.body.clone(), context)
            }
        }
    };
    let message = contact::with_timer(message, m.expiration);
    let mut options = SendOptions::default().with_message_id(id);
    if m.expiration > 0 {
        options = options.with_ephemeral_expiration(m.expiration);
    }
    client
        .send(SendRequest::new(&to, message).with_options(options))
        .await?;
    Ok(())
}

/// The context of a reply in `to` that quotes `q`.
pub(super) fn quoting(
    client: &Client,
    to: &Jid,
    q: &OutQuote,
    mentions: &[String],
) -> Result<wa::ContextInfo> {
    use whatsapp_rust::wacore::proto_helpers::{MessageBuilderExt, MessageExt};
    let mut context = wa::ContextInfo::default();
    context.mentioned_jid = mentions.to_vec();
    context.stanza_id = Some(q.msg_id.clone());
    context.participant = Some(if q.sender == ME {
        // Our own message: name us as its author, by the same kind of id the
        // chat uses.
        let own = if to.server == Server::Group {
            client.lid().or_else(|| client.pn())
        } else {
            client.pn()
        };
        own.map(|j| jid(&j)).context("own id unknown")?
    } else {
        q.sender.clone()
    });
    // A private reply says which group the message was in.
    context.remote_jid = q.chat.clone();
    // Quote the original as it was sent, or failing that its text.
    let original = q
        .raw
        .as_deref()
        .and_then(|raw| waproto::protobuf::Message::decode_from_slice(raw).ok())
        .filter(|m| !contains_once(m))
        .unwrap_or_else(|| wa::Message::text(q.preview.clone()));
    context.quoted_message =
        waproto::protobuf::MessageField::from_box(original.prepare_for_quote());
    Ok(context)
}

/// A response with the message it answers quoted.
pub(super) fn answer(
    client: &Client,
    to: &Jid,
    m: &Outgoing,
    mut response: wa::Message,
) -> Result<wa::Message> {
    use whatsapp_rust::wacore::proto_helpers::MessageExt;
    let q = m.quote.as_ref().context("answer without its question")?;
    let context = quoting(client, to, q, &[])?;
    anyhow::ensure!(response.set_context_info(context), "answer can't quote");
    Ok(response)
}

/// Save the answer to a business message with its outbox entry. False if the
/// message offers no such choice, or can't be answered.
pub(super) fn queue_response(
    store: &mut Store,
    row: i64,
    pick: crate::model::ReplyPick,
    id: &str,
    now: i64,
) -> Result<bool> {
    let Some((chat, raw)) = store.raw_message(row)? else {
        return Ok(false);
    };
    // Channels and Status take no answers.
    if chat.ends_with("@newsletter") || chat == "status@broadcast" {
        return Ok(false);
    }
    let response = <wa::Message as waproto::protobuf::Message>::decode_from_slice(&raw)
        .ok()
        .and_then(|original| interactive::response(&original, pick));
    let Some((label, response)) = response else {
        return Ok(false);
    };
    let bytes = waproto::protobuf::Message::encode_to_vec(&response);
    store.write(|w| w.queue_response(&chat, id, &label, now, row, &bytes))?;
    Ok(true)
}

/// Hand every waiting outbox message to the sender task. Each is marked as
/// attempted first, so a crash can never send it twice.
pub(super) fn flush_outbox(store: &mut Store, sender: &UnboundedSender<Outgoing>) -> Result<()> {
    for m in store.write(|w| w.outbox_pending())? {
        store.write(|w| w.mark_attempted(m.row))?;
        let row = m.row;
        let _ = sender.send(m);
        // Plugins see what we send as well as what comes in.
        if let Some(crate::store::SentMessage {
            chat,
            id,
            ts,
            kind,
            text,
        }) = store.sent_message(row)?
            && kind != Kind::ViewOnce
        {
            crate::plugins::request(crate::plugins::Request::Message(
                crate::plugins::NewMessage {
                    chat_name: store.chat_name(&chat)?,
                    sender_name: "You".to_owned(),
                    sender: ME.to_owned(),
                    chat,
                    from_me: true,
                    id,
                    ts,
                    kind: kind.as_str().to_owned(),
                    text,
                },
            ));
        }
    }
    Ok(())
}

/// A fresh message id in the same form WhatsApp's own clients use.
pub(super) fn new_message_id() -> String {
    let mut bytes = [0u8; 9];
    getrandom::fill(&mut bytes).expect("system random source");
    let hex: String = bytes.iter().map(|b| format!("{b:02X}")).collect();
    format!("3EB0{hex}")
}
