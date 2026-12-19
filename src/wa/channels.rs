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
