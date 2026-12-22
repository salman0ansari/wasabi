//! The account changes and lookups behind the contact and group panels:
//! About text, blocking and disappearing messages.
use super::*;
use std::collections::HashMap;
use whatsapp_rust::UserInfo;

/// Someone's About text; None when there is none or it's private.
pub(super) async fn about(
    client: Arc<Client>,
    address: String,
    reply: tokio::sync::oneshot::Sender<Option<String>>,
) {
    let Ok(jid) = address.parse::<Jid>() else {
        return;
    };
    match client.contacts().get_user_info(&[jid]).await {
        Ok(info) => {
            let _ = reply.send(first_status(info));
        }
        Err(e) => log::warn!("could not read a contact's About: {e:#}"),
    }
}

fn first_status(info: HashMap<Jid, UserInfo>) -> Option<String> {
    info.into_values()
        .find_map(|u| u.status)
        .filter(|s| !s.trim().is_empty())
}

/// Read who is blocked, so their chats say so.
pub(super) async fn load_blocklist(client: Arc<Client>, done: UnboundedSender<Done>) {
    match client.blocking().get_blocklist().await {
        Ok(list) => {
            let ids = list.iter().map(|e| self::jid(&e.jid)).collect();
            let _ = done.send(Done::Blocklist(ids));
        }
        Err(e) => log::warn!("could not read the blocked list: {e:#}"),
    }
}

pub(super) async fn set_blocked(
    client: Arc<Client>,
    chat: String,
    blocked: bool,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let jid: Jid = chat.parse()?;
        if blocked {
            client.blocking().block(&jid).await?;
        } else {
            client.blocking().unblock(&jid).await?;
        }
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Block(vec![chat], blocked),
        Err(e) => {
            log::warn!("blocking failed: {e:#}");
            let verb = if blocked { "block" } else { "unblock" };
            let _ = done.send(Done::Block(vec![chat], !blocked));
            Done::Failed(format!("Couldn't {verb} this contact: {e}"))
        }
    });
}

pub(super) async fn set_timer(
    client: Arc<Client>,
    chat: String,
    secs: u32,
    before: Option<u32>,
    done: UnboundedSender<Done>,
) {
    let result = async {
        let jid: Jid = chat.parse()?;
        if jid.server == Server::Group {
            client.groups().set_ephemeral(jid, secs).await?;
        } else {
            client.set_chat_disappearing_timer(jid, secs).await?;
        }
        anyhow::Ok(())
    }
    .await;
    let _ = done.send(match result {
        Ok(()) => Done::Timer(chat, secs),
        Err(e) => {
            log::warn!("changing disappearing messages failed: {e:#}");
            if let Some(before) = before {
                let _ = done.send(Done::Timer(chat, before));
            }
            Done::Failed(format!("Couldn't change disappearing messages: {e}"))
        }
    });
}

/// The timer a message announces, when it is a change to the chat's.
fn announced_timer(message: &wa::Message) -> Option<u32> {
    use wa::message::protocol_message::Type;
    use whatsapp_rust::wacore::proto_helpers::MessageExt;
    let pm = message.get_base_message().protocol_message.as_option()?;
    (pm.r#type == Some(Type::EphemeralSetting)).then(|| pm.ephemeral_expiration.unwrap_or(0))
}

/// Keep a timer change that arrived as a message, ours or theirs.
pub(super) fn note_timer(w: &Writer<'_>, chat: &str, message: &wa::Message) -> Result<()> {
    match announced_timer(message) {
        Some(secs) => w.set_timer(chat, secs),
        None => Ok(()),
    }
}

/// Mark an outgoing message to disappear as the rest of its chat does.
/// Plain text has nowhere to say so, so it goes as extended text.
pub(super) fn with_timer(mut message: wa::Message, secs: u32) -> wa::Message {
    if secs > 0
        && let Some(text) = message.conversation.take()
    {
        let mut extended = wa::message::ExtendedTextMessage::default();
        extended.text = Some(text);
        message.extended_text_message = Some(extended).into();
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timer_turns_plain_text_into_text_that_can_carry_it() {
        let plain = || {
            let mut m = wa::Message::default();
            m.conversation = Some("hi".into());
            m
        };
        assert_eq!(with_timer(plain(), 0).conversation.as_deref(), Some("hi"));
        let timed = with_timer(plain(), 86_400);
        assert!(timed.conversation.is_none());
        assert_eq!(
            timed
                .extended_text_message
                .as_option()
                .and_then(|t| t.text.as_deref()),
            Some("hi")
        );
    }

    #[test]
    fn only_timer_messages_announce_a_timer() {
        let mut m = wa::Message::default();
        assert_eq!(announced_timer(&m), None);
        let mut pm = wa::message::ProtocolMessage::default();
        pm.r#type = Some(wa::message::protocol_message::Type::EphemeralSetting);
        pm.ephemeral_expiration = Some(604_800);
        m.protocol_message = Some(pm).into();
        assert_eq!(announced_timer(&m), Some(604_800));
    }
}
