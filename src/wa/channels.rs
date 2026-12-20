//! Channels: which ones are followed, and their latest posts. Posts are
//! fetched on demand; WhatsApp also pushes new ones while connected.

use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;
use whatsapp_rust::prelude::*;
use whatsapp_rust::waproto::whatsapp as wa;

use super::{Done, jid};

/// Posts fetched per channel.
const PAGE: u32 = 30;

pub(super) struct Post {
    pub id: String,
    pub ts: i64,
    /// We're an admin and posted it.
    pub from_me: bool,
    pub message: wa::Message,
}

/// Read the channels followed, then each one's latest posts.
pub(super) async fn refresh(client: Arc<Client>, done: UnboundedSender<Done>) {
    let followed = match client.newsletter().list_subscribed().await {
        Ok(list) => list,
        Err(e) => {
            log::warn!("could not list channels: {e:?}");
            return;
        }
    };
    let _ = done.send(Done::Followed(
        followed
            .iter()
            .map(|m| (jid(&m.jid), m.name.clone()))
            .collect(),
    ));
    for meta in followed {
        load(&client, &meta.jid, &done).await;
    }
}

/// Follow the channel behind an invite link, then fetch its posts.
pub(super) async fn follow(client: Arc<Client>, link: String, done: UnboundedSender<Done>) {
    let Some(code) = invite_code(&link) else {
        let _ = done.send(Done::Failed("That isn't a channel link".into()));
        return;
    };
    let newsletter = client.newsletter();
    let joined = match newsletter.get_metadata_by_invite(code).await {
        // The join's answer may leave the name out; the lookup has it.
        Ok(meta) => newsletter.join(&meta.jid).await.map(|_| meta),
        Err(e) => Err(e),
    };
    match joined {
        Ok(meta) => {
            let _ = done.send(Done::Channel(jid(&meta.jid), meta.name.clone()));
            load(&client, &meta.jid, &done).await;
        }
        Err(e) => {
            log::warn!("could not follow a channel: {e:?}");
            let _ = done.send(Done::Failed("Couldn't follow that channel".into()));
        }
    }
}

pub(super) async fn unfollow(client: Arc<Client>, chat: String, done: UnboundedSender<Done>) {
    let result = match chat.parse::<Jid>() {
        Ok(j) if chat.ends_with("@newsletter") => client.newsletter().leave(&j).await.is_ok(),
        _ => false,
    };
    let _ = done.send(if result {
        Done::Unfollowed(chat)
    } else {
        Done::Failed("Couldn't unfollow that channel".into())
    });
}

/// The code in a link like https://whatsapp.com/channel/CODE, or the code alone.
fn invite_code(link: &str) -> Option<&str> {
    let link = link.trim().trim_end_matches('/');
    let code = match link.split_once("whatsapp.com/channel/") {
        Some((_, code)) => code,
        None if !link.contains('/') => link,
        None => return None,
    };
    let code = code.split(['?', '#', '/']).next()?;
    (!code.is_empty() && code.chars().all(|c| c.is_ascii_alphanumeric())).then_some(code)
}

/// Fetch one channel's latest posts.
pub(super) async fn open(client: Arc<Client>, chat: String, done: UnboundedSender<Done>) {
    match chat.parse::<Jid>() {
        Ok(j) if chat.ends_with("@newsletter") => load(&client, &j, &done).await,
        _ => log::warn!("not a channel"),
    }
}

async fn load(client: &Client, channel: &Jid, done: &UnboundedSender<Done>) {
    match client
        .newsletter()
        .get_messages(channel.clone(), PAGE, None)
        .await
    {
        Ok(messages) => {
            log::debug!(
                "channel page: {} posts, {} without id, {} without content",
                messages.len(),
                messages.iter().filter(|m| m.message_id.is_none()).count(),
                messages.iter().filter(|m| m.message.is_none()).count(),
            );
            let posts = messages
                .into_iter()
                .filter_map(|m| {
                    Some(Post {
                        id: m.message_id.as_ref()?.to_string(),
                        ts: i64::try_from(m.timestamp).ok()?,
                        from_me: m.is_sender,
                        message: m.message?,
                    })
                })
                .collect();
            let _ = done.send(Done::Posts(jid(channel), posts));
        }
        Err(e) => log::warn!("could not load a channel: {e:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::invite_code;

    #[test]
    fn invite_codes_come_from_links_or_alone() {
        for link in [
            "https://whatsapp.com/channel/0029VaAbC123",
            "whatsapp.com/channel/0029VaAbC123/",
            "https://www.whatsapp.com/channel/0029VaAbC123?lang=en",
            " 0029VaAbC123 ",
        ] {
            assert_eq!(invite_code(link), Some("0029VaAbC123"), "{link}");
        }
        assert_eq!(invite_code("https://example.com/0029VaAbC123"), None);
        assert_eq!(invite_code("https://whatsapp.com/channel/"), None);
    }
}
