//! Product-facing outgoing request types.
//!
//! A request captures its destination at creation time. UI selection state is
//! deliberately absent, so a later chat switch cannot redirect an in-flight
//! send. Protocol messages and transport handles stay behind the desktop
//! backend boundary.

use serde::{Deserialize, Serialize};

use crate::{ChatId, MessageId, TransferId};

/// One immutable outgoing operation submitted by the product UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendRequest {
    pub chat: ChatId,
    pub content: SendContent,
}

impl SendRequest {
    pub fn text(chat: ChatId, body: impl Into<String>) -> Self {
        Self {
            chat,
            content: SendContent::Text {
                body: body.into(),
                reply_to: None,
            },
        }
    }

    pub fn reply(chat: ChatId, body: impl Into<String>, reply_to: MessageId) -> Self {
        Self {
            chat,
            content: SendContent::Text {
                body: body.into(),
                reply_to: Some(reply_to),
            },
        }
    }

    pub fn text_with_mentions(
        chat: ChatId,
        body: impl Into<String>,
        reply_to: Option<MessageId>,
        mentions: Vec<ChatId>,
    ) -> Self {
        Self {
            chat,
            content: SendContent::TextWithMentions {
                body: body.into(),
                reply_to,
                mentions,
            },
        }
    }

    pub fn attachment(chat: ChatId, transfer: TransferId, caption: Option<String>) -> Self {
        Self {
            chat,
            content: SendContent::Attachment {
                transfer,
                caption,
                reply_to: None,
            },
        }
    }

    pub fn attachment_reply(
        chat: ChatId,
        transfer: TransferId,
        caption: Option<String>,
        reply_to: MessageId,
    ) -> Self {
        Self {
            chat,
            content: SendContent::Attachment {
                transfer,
                caption,
                reply_to: Some(reply_to),
            },
        }
    }

    pub fn contact(
        chat: ChatId,
        display_name: impl Into<String>,
        phone_number: impl Into<String>,
    ) -> Self {
        Self {
            chat,
            content: SendContent::Contact {
                display_name: display_name.into(),
                phone_number: phone_number.into(),
            },
        }
    }

    pub fn location(
        chat: ChatId,
        latitude: impl Into<String>,
        longitude: impl Into<String>,
        name: Option<String>,
        address: Option<String>,
    ) -> Self {
        Self {
            chat,
            content: SendContent::Location {
                latitude: latitude.into(),
                longitude: longitude.into(),
                name,
                address,
            },
        }
    }
}

/// Payloads supported by the typed outbox boundary.
///
/// Media variants will be additive here; opaque media handles will keep raw
/// bytes and protocol metadata out of the UI process model.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum SendContent {
    Text {
        body: String,
        #[serde(default)]
        reply_to: Option<MessageId>,
    },
    TextWithMentions {
        body: String,
        #[serde(default)]
        reply_to: Option<MessageId>,
        mentions: Vec<ChatId>,
    },
    Attachment {
        transfer: TransferId,
        caption: Option<String>,
        #[serde(default)]
        reply_to: Option<MessageId>,
    },
    Contact {
        display_name: String,
        phone_number: String,
    },
    Location {
        latitude: String,
        longitude: String,
        name: Option<String>,
        address: Option<String>,
    },
}

/// Confirmation that the durable send pipeline accepted and published the
/// request under this immutable message identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendReceipt {
    pub message: MessageId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_request_captures_destination_and_body() {
        let request = SendRequest::text(ChatId::new("group-a@g.us"), "hello");
        assert_eq!(request.chat.as_str(), "group-a@g.us");
        assert_eq!(
            request.content,
            SendContent::Text {
                body: "hello".to_string(),
                reply_to: None,
            }
        );
    }

    #[test]
    fn attachment_request_captures_destination_transfer_and_caption() {
        let request = SendRequest::attachment(
            ChatId::new("chat-a@s.whatsapp.net"),
            TransferId::new("transfer-a"),
            Some("caption".to_string()),
        );
        assert_eq!(request.chat.as_str(), "chat-a@s.whatsapp.net");
        assert_eq!(
            request.content,
            SendContent::Attachment {
                transfer: TransferId::new("transfer-a"),
                caption: Some("caption".to_string()),
                reply_to: None,
            }
        );
    }

    #[test]
    fn reply_request_captures_target_with_destination() {
        let request = SendRequest::reply(
            ChatId::new("group-a@g.us"),
            "answer",
            MessageId::new("quoted-a"),
        );
        assert_eq!(
            request.content,
            SendContent::Text {
                body: "answer".to_string(),
                reply_to: Some(MessageId::new("quoted-a")),
            }
        );
    }

    #[test]
    fn mention_request_keeps_opaque_participants_with_reply_context() {
        let request = SendRequest::text_with_mentions(
            ChatId::new("group-a@g.us"),
            "hello @Ada",
            Some(MessageId::new("quoted-a")),
            vec![ChatId::new("15551234567@s.whatsapp.net")],
        );
        assert!(matches!(
            request.content,
            SendContent::TextWithMentions { mentions, .. }
                if mentions == vec![ChatId::new("15551234567@s.whatsapp.net")]
        ));
    }

    #[test]
    fn contact_and_location_requests_capture_the_selected_chat() {
        let contact =
            SendRequest::contact(ChatId::new("chat-a@s.whatsapp.net"), "Ada", "15551234567");
        assert!(matches!(contact.content, SendContent::Contact { .. }));
        let location = SendRequest::location(
            ChatId::new("chat-a@s.whatsapp.net"),
            "19.076",
            "72.8777",
            Some("Mumbai".into()),
            None,
        );
        assert!(matches!(location.content, SendContent::Location { .. }));
    }
}
