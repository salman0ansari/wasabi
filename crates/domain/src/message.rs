//! Message/chat projection models — bounded, UI-shaped views over durable
//! state. The database is authoritative; these are read projections
//!.

use serde::{Deserialize, Serialize};

use crate::ids::{ChatId, LocalCursor, MediaId, MessageId};
use crate::{AvatarRef, ChatKind, Draft};

/// One row of the virtualized chat list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChatSummary {
    pub id: ChatId,
    pub kind: ChatKind,
    pub display_name: Option<String>,
    /// Milliseconds since epoch; ordering key for the chat list.
    pub last_activity_ms: i64,
    pub last_message_preview: Option<String>,
    /// -1 means "manually marked unread" sentinel (upstream semantics).
    pub unread_count: i64,
    pub pinned_at_ms: Option<i64>,
    pub muted_until_ms: Option<i64>,
    pub archived: bool,
    /// Wasabi device-local preference; distinct from protocol-backed pinning.
    pub favorite: bool,
    /// Non-empty draft body preview, hydrated with the chat page.
    pub draft_preview: Option<String>,
    /// Full device-local composer state for restoring reply/edit context.
    #[serde(default)]
    pub draft: Option<Draft>,
    /// Last known profile-photo identifier from contact or group cache.
    #[serde(default)]
    pub avatar: Option<AvatarRef>,
}

/// Direction of a message relative to this account.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageDirection {
    Incoming,
    Outgoing,
}

/// Delivery lifecycle for outgoing messages (monotonic; upstream status scale).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MessageStatus {
    Pending,
    ServerAck,
    Delivered,
    Read,
    Failed,
}

/// Sender identity as displayed. Full JIDs never leave the repository layer
/// unredacted into logs; the UI receives display-ready pieces.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SenderJid {
    /// Bare user identity (PN or LID canonical form).
    pub bare: String,
    /// Resolved display name if known.
    pub push_name: Option<String>,
}

/// One message row in the sliding window projection.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MessageRow {
    pub id: MessageId,
    pub chat: ChatId,
    pub direction: MessageDirection,
    pub sender: SenderJid,
    /// Sort timestamp (server-corrected when known), milliseconds.
    pub timestamp_ms: i64,
    /// Arrival-order tiebreak within the same millisecond (session-local).
    pub seq: LocalCursor,
    pub kind: MessageKind,
    #[serde(default)]
    pub quoted: Option<QuotedMessage>,
    #[serde(default)]
    pub reactions: Vec<ReactionSummary>,
    pub status: MessageStatus,
    pub edited_at_ms: Option<i64>,
    pub revoked: bool,
    pub starred: bool,
}

/// One display aggregate for all active reactions using the same emoji.
/// Sender identities stay behind the repository boundary; the UI only needs
/// a count and whether the linked account owns one of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionSummary {
    pub emoji: String,
    pub count: u32,
    pub reacted_by_me: bool,
}

/// One person who reacted, already resolved to a display label.
/// Raw JIDs stay behind the repository; missing names use the same short
/// identity the timeline already shows for senders.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReactionActor {
    pub display_name: String,
    pub emoji: String,
    pub is_self: bool,
}

/// One per-user delivery or read receipt, already resolved to a display label.
/// Incoming messages never produce these; an empty list means the store had
/// no rows, not that readers were invented.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiptActor {
    pub display_name: String,
    pub status: MessageStatus,
    pub timestamp_ms: i64,
}

/// Conservative WhatsApp Web edit entry-point window. The server remains
/// authoritative and may reject an edit sooner for account-specific policy.
pub const MESSAGE_EDIT_WINDOW_MS: i64 = 20 * 60 * 1_000;

impl MessageRow {
    /// Whether the desktop product may offer text editing at `now_ms`.
    /// Pending/failed rows use Retry instead; incoming, revoked, media, and
    /// expired rows never expose an inert Edit command.
    pub fn can_edit_text_at(&self, now_ms: i64) -> bool {
        self.direction == MessageDirection::Outgoing
            && matches!(self.kind, MessageKind::Text { .. })
            && !self.revoked
            && matches!(
                self.status,
                MessageStatus::ServerAck | MessageStatus::Delivered | MessageStatus::Read
            )
            && now_ms >= self.timestamp_ms
            && now_ms.saturating_sub(self.timestamp_ms) <= MESSAGE_EDIT_WINDOW_MS
    }

    /// Whether the desktop product may offer Forward for this row.
    /// View-once, unavailable, revoked, and system rows stay ineligible;
    /// protocol and store checks still run at submit time.
    pub fn can_forward(&self) -> bool {
        !self.revoked && self.kind.is_forwardable()
    }
}

/// Display-safe reply context projected from a message's protocol context.
/// The quoted payload is reduced to a short preview; nested protobuf content
/// and transport metadata never cross the product boundary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuotedMessage {
    pub id: MessageId,
    pub sender: Option<String>,
    pub preview: String,
}

/// Whether a media payload can be recovered without exposing its transport
/// credentials to the UI. `Local` is reserved for a verified cache hit;
/// repository projections currently report `Remote` or `Unavailable`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaAvailability {
    Remote,
    Local,
    Unavailable,
}

/// Display-safe metadata for a media payload. Download paths, encryption keys,
/// hashes, thumbnails, and raw bytes remain owned by the media service.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaDescriptor {
    pub id: MediaId,
    pub mime_type: Option<String>,
    pub file_name: Option<String>,
    pub file_size: Option<u64>,
    pub duration_seconds: Option<u32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub availability: MediaAvailability,
}

/// Content kind actually rendered today. Media payloads stay behind media
/// handles — bytes never ride through here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Text {
        body: String,
    },
    Image {
        caption: Option<String>,
        media: MediaDescriptor,
    },
    Video {
        caption: Option<String>,
        video_note: bool,
        media: MediaDescriptor,
    },
    Audio {
        voice_note: bool,
        media: MediaDescriptor,
    },
    Document {
        media: MediaDescriptor,
    },
    Sticker {
        animated: bool,
        media: MediaDescriptor,
    },
    /// Received place pin. Coordinates are display-formatted strings so this
    /// kind can stay `Eq`; vCard/proto blobs never appear here.
    Location {
        name: Option<String>,
        address: Option<String>,
        latitude: Option<String>,
        longitude: Option<String>,
        live: bool,
    },
    /// Received contact card or contact array. `contacts` is the shared count
    /// (1 for a single card); display names are proto labels, never parsed from
    /// vCard text.
    Contact {
        display_name: String,
        contacts: usize,
    },
    /// Received poll or quiz creation. Option names are proto labels; vote
    /// ciphertext, option hashes, encryption keys, and the quiz answer never
    /// cross this boundary. The backend reloads those details when voting.
    Poll {
        name: String,
        options: Vec<String>,
        selectable_count: u32,
        quiz: bool,
    },
    /// Received business template, reply-buttons, list, or native-flow card.
    /// URL/call/copy values are display-safe. Reply actions carry only the
    /// opaque selection id required by the backend response path.
    Interactive {
        kind: InteractiveCardKind,
        title: Option<String>,
        body: Option<String>,
        footer: Option<String>,
        list_button: Option<String>,
        buttons: Vec<InteractiveButton>,
        sections: Vec<InteractiveListSection>,
    },
    /// Reply to a template, button, list, or native-flow choice.
    InteractiveReply {
        kind: InteractiveReplyKind,
        label: String,
        detail: Option<String>,
    },
    Event {
        name: String,
        description: Option<String>,
        canceled: bool,
    },
    GroupInvite {
        group_name: String,
        caption: Option<String>,
    },
    Reaction {
        emoji: String,
    },
    System {
        text: String,
    },
    Unavailable {
        reason: UnavailableMessageReason,
    },
    Unknown,
}

/// Which business card this row came from. Labels stay display-only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractiveCardKind {
    Template,
    Buttons,
    List,
    Flow,
}

/// How a stored reply chose an interactive option.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractiveReplyKind {
    Button,
    List,
    Template,
    Flow,
}

/// What tapping a rendered button may do. Reply sending is not represented.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum InteractiveButtonKind {
    Reply,
    Url,
    Call,
    Copy,
    Other,
}

/// One display-safe button on a template, buttons, or native-flow card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveButton {
    pub label: String,
    pub kind: InteractiveButtonKind,
    /// http(s) URL, `tel:` target, copy payload, or an opaque reply id.
    pub action: Option<String>,
}

/// One section of a list message. Row ids remain opaque selection actions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveListSection {
    pub title: Option<String>,
    pub rows: Vec<InteractiveListRow>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InteractiveListRow {
    pub title: String,
    pub description: Option<String>,
    /// Opaque row id required to send the selection back.
    pub action: Option<String>,
}

impl MessageKind {
    /// Content the product may copy into another chat. Media includes photos,
    /// video, audio, documents, and stickers; location, contact, and poll
    /// rows have real stored payloads and follow the same entry point.
    pub fn is_forwardable(&self) -> bool {
        match self {
            Self::Text { .. }
            | Self::Image { .. }
            | Self::Video { .. }
            | Self::Audio { .. }
            | Self::Document { .. }
            | Self::Sticker { .. }
            | Self::Location { .. }
            | Self::Contact { .. }
            | Self::Poll { .. }
            | Self::Interactive { .. }
            | Self::InteractiveReply { .. }
            | Self::Event { .. }
            | Self::GroupInvite { .. } => true,
            Self::Reaction { .. }
            | Self::System { .. }
            | Self::Unavailable { .. }
            | Self::Unknown => false,
        }
    }
}

/// Why a durable message row cannot expose its original content on this
/// companion device. Each reason has a distinct recovery expectation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnavailableMessageReason {
    /// Encryption material may still arrive or a placeholder resend may heal
    /// the row; the content is not permanently lost yet.
    WaitingForDecryption,
    /// Companion devices are intentionally not given view-once payloads.
    ViewOnceOnPhone,
    /// Hosted fanout content is unavailable to companion clients.
    HostedContent,
    /// A known bot fanout cannot be rendered by this client.
    BotContent,
}

#[cfg(test)]
mod edit_tests {
    use super::*;

    fn row(timestamp_ms: i64) -> MessageRow {
        MessageRow {
            id: MessageId::new("message-a"),
            chat: ChatId::new("chat-a@s.whatsapp.net"),
            direction: MessageDirection::Outgoing,
            sender: SenderJid {
                bare: "me@s.whatsapp.net".to_string(),
                push_name: None,
            },
            timestamp_ms,
            seq: LocalCursor(1),
            kind: MessageKind::Text {
                body: "before".to_string(),
            },
            quoted: None,
            reactions: Vec::new(),
            status: MessageStatus::Delivered,
            edited_at_ms: None,
            revoked: false,
            starred: false,
        }
    }

    #[test]
    fn acknowledged_outgoing_text_is_editable_only_inside_window() {
        let now = 2_000_000;
        assert!(row(now - MESSAGE_EDIT_WINDOW_MS).can_edit_text_at(now));
        assert!(!row(now - MESSAGE_EDIT_WINDOW_MS - 1).can_edit_text_at(now));

        let mut incoming = row(now);
        incoming.direction = MessageDirection::Incoming;
        assert!(!incoming.can_edit_text_at(now));

        let mut pending = row(now);
        pending.status = MessageStatus::Pending;
        assert!(!pending.can_edit_text_at(now));

        let mut media = row(now);
        media.kind = MessageKind::Unknown;
        assert!(!media.can_edit_text_at(now));
    }
}

#[cfg(test)]
mod forward_tests {
    use super::*;

    fn media() -> MediaDescriptor {
        MediaDescriptor {
            id: MediaId::new("media-a"),
            mime_type: Some("image/jpeg".to_string()),
            file_name: None,
            file_size: None,
            duration_seconds: None,
            width: None,
            height: None,
            availability: MediaAvailability::Remote,
        }
    }

    fn row(kind: MessageKind) -> MessageRow {
        MessageRow {
            id: MessageId::new("message-a"),
            chat: ChatId::new("chat-a@s.whatsapp.net"),
            direction: MessageDirection::Incoming,
            sender: SenderJid {
                bare: "sender@s.whatsapp.net".to_string(),
                push_name: None,
            },
            timestamp_ms: 1,
            seq: LocalCursor(1),
            kind,
            quoted: None,
            reactions: Vec::new(),
            status: MessageStatus::Delivered,
            edited_at_ms: None,
            revoked: false,
            starred: false,
        }
    }

    #[test]
    fn text_and_media_are_forwardable() {
        assert!(
            row(MessageKind::Text {
                body: "hello".to_string()
            })
            .can_forward()
        );
        assert!(
            row(MessageKind::Image {
                caption: None,
                media: media(),
            })
            .can_forward()
        );
        assert!(
            row(MessageKind::Video {
                caption: None,
                video_note: false,
                media: media(),
            })
            .can_forward()
        );
        assert!(
            row(MessageKind::Audio {
                voice_note: false,
                media: media(),
            })
            .can_forward()
        );
        assert!(row(MessageKind::Document { media: media() }).can_forward());
        assert!(
            row(MessageKind::Sticker {
                animated: false,
                media: media(),
            })
            .can_forward()
        );
    }

    #[test]
    fn revoked_system_unavailable_and_view_once_are_not_forwardable() {
        let mut revoked = row(MessageKind::Text {
            body: "hello".to_string(),
        });
        revoked.revoked = true;
        assert!(!revoked.can_forward());

        assert!(
            !row(MessageKind::System {
                text: "group created".to_string()
            })
            .can_forward()
        );
        assert!(
            !row(MessageKind::Unavailable {
                reason: UnavailableMessageReason::WaitingForDecryption,
            })
            .can_forward()
        );
        assert!(
            !row(MessageKind::Unavailable {
                reason: UnavailableMessageReason::ViewOnceOnPhone,
            })
            .can_forward()
        );
        assert!(
            !row(MessageKind::Reaction {
                emoji: "👍".to_string()
            })
            .can_forward()
        );
        assert!(!row(MessageKind::Unknown).can_forward());
    }
}

/// A keyset page of messages, ordered newest→oldest.
#[derive(Clone, Debug)]
pub struct MessagePage {
    pub rows: Vec<MessageRow>,
    /// Cursor of the oldest row; pass back to fetch the page before it.
    /// `None` when the beginning of history is reached.
    pub next_before: Option<PageCursor>,
}

/// A bounded message window centered on one durable search/action target.
/// Rows use the same newest→oldest ordering as [`MessagePage`].
#[derive(Clone, Debug)]
pub struct MessageContext {
    pub rows: Vec<MessageRow>,
    pub anchor: MessageId,
    pub has_more_older: bool,
    pub has_more_newer: bool,
}

/// Opaque pagination cursor handed back by the repository.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageCursor {
    pub timestamp_ms: i64,
    pub seq: LocalCursor,
}
