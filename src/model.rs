//! Plain data types shared by every module. No Rune, SQL or SDK types here.

use crate::settings::ChatColour;

/// Someone with Status posts from the last day.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusPoster {
    pub jid: String,
    pub name: String,
    /// Their newest post.
    pub last_ts: i64,
    pub count: usize,
    /// Posts not opened here yet.
    pub unseen: usize,
}

/// A chat as shown in the inbox.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatSummary {
    pub jid: String,
    pub name: String,
    pub last_ts: i64,
    pub last_preview: Option<String>,
    pub last_from_me: bool,
    pub last_status: Option<Status>,
    pub unread: u32,
    pub pinned: bool,
    pub archived: bool,
    /// Muted now (a mute that has ended doesn't count).
    pub muted: bool,
    /// Unsent text left in the message box.
    pub draft: Option<String>,
    /// Its own background, where it isn't that of the other chats.
    pub background: Option<ChatColour>,
    pub is_group: bool,
    /// In the account's Favourites list.
    pub favorite: bool,
}

/// One message row in a thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    /// Stable local row id: the UI keys list rows on this.
    pub row: i64,
    pub chat_jid: String,
    pub msg_id: String,
    pub sender_jid: String,
    pub sender_name: Option<String>,
    pub from_me: bool,
    pub ts: i64,
    pub kind: Kind,
    /// The first history import did not keep download information.
    pub has_original: bool,
    pub details: Details,
    pub body: Option<String>,
    pub edited: bool,
    pub status: Status,
    /// The message this one replies to.
    pub quote: Option<Quote>,
    /// Reactions, one entry per emoji, in the order they were first used.
    pub reactions: Vec<Reaction>,
    pub forwarded: bool,
    /// A poll's options and votes, for polls.
    pub poll: Option<Poll>,
    /// What plugins asked about showing it.
    pub plugin: Option<PluginView>,
    /// Starred, on this device or another.
    pub starred: bool,
    /// Pinned in its chat, and not yet run out.
    pub pinned: bool,
}

/// How plugins asked for a message to be shown. The message itself is
/// unchanged.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PluginView {
    /// The plugin that hid it.
    pub hidden_by: Option<String>,
    /// Text shown in place of the message's own, and the plugin's name.
    pub replaced: Option<(String, String)>,
    /// Notes shown under it, each with its plugin's name.
    pub notes: Vec<(String, String)>,
}

/// A poll's options with their votes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Poll {
    pub options: Vec<PollOption>,
    /// How many people have voted.
    pub voters: u32,
    /// Voters may choose more than one option.
    pub multiple: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PollOption {
    pub name: String,
    pub votes: u32,
    /// We chose it.
    pub mine: bool,
}

/// A download can finish after a message was deleted and its row reused.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MediaKey {
    pub row: i64,
    pub chat: String,
    pub sender: String,
    pub id: String,
}

impl Message {
    pub fn media_key(&self) -> MediaKey {
        MediaKey {
            row: self.row,
            chat: self.chat_jid.clone(),
            sender: self.sender_jid.clone(),
            id: self.msg_id.clone(),
        }
    }
}

/// One emoji's reactions to a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reaction {
    pub emoji: String,
    pub count: u32,
    /// Whether one of them is ours.
    pub mine: bool,
}

/// The quoted part of a reply, as shown above its text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Quote {
    pub msg_id: String,
    /// "You", a contact name, or a number. None if WhatsApp didn't say.
    pub author: Option<String>,
    /// The name of the group a private reply quotes from.
    pub group: Option<String>,
    pub preview: String,
}

impl Quote {
    /// The line above the preview, like "Asha · Weekend hike".
    pub fn heading(&self) -> Option<String> {
        match (&self.author, &self.group) {
            (Some(author), Some(group)) => Some(format!("{author} · {group}")),
            (author, group) => author.clone().or_else(|| group.clone()),
        }
    }
}

/// What a message is, for rendering. Media may have a caption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
    Album,
    Video,
    Audio,
    Voice,
    Document,
    Sticker,
    Contact,
    Location,
    Poll,
    Event,
    /// A call record shown in the chat.
    Call,
    /// Only a placeholder persists. Live media can be opened once in memory.
    ViewOnce,
    /// Deleted for everyone: the content is gone, only a placeholder stays.
    Deleted,
    /// Anything wasabi can't render yet.
    Unsupported,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Text => "text",
            Kind::Image => "image",
            Kind::Album => "album",
            Kind::Video => "video",
            Kind::Audio => "audio",
            Kind::Voice => "voice",
            Kind::Document => "document",
            Kind::Sticker => "sticker",
            Kind::Contact => "contact",
            Kind::Location => "location",
            Kind::Poll => "poll",
            Kind::Event => "event",
            Kind::Call => "call",
            Kind::ViewOnce => "view_once",
            Kind::Deleted => "deleted",
            Kind::Unsupported => "unsupported",
        }
    }

    pub fn parse(s: &str) -> Kind {
        match s {
            "text" => Kind::Text,
            "image" => Kind::Image,
            "album" => Kind::Album,
            "video" => Kind::Video,
            "audio" => Kind::Audio,
            "voice" => Kind::Voice,
            "document" => Kind::Document,
            "sticker" => Kind::Sticker,
            "contact" => Kind::Contact,
            "location" => Kind::Location,
            "poll" => Kind::Poll,
            "event" => Kind::Event,
            "call" => Kind::Call,
            "view_once" => Kind::ViewOnce,
            "deleted" => Kind::Deleted,
            _ => Kind::Unsupported,
        }
    }

    /// Short label used for previews and placeholders.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Text => "",
            Kind::Image => "Photo",
            Kind::Album => "Album",
            Kind::Video => "Video",
            Kind::Audio => "Audio",
            Kind::Voice => "Voice message",
            Kind::Document => "Document",
            Kind::Sticker => "Sticker",
            Kind::Contact => "Contact",
            Kind::Location => "Location",
            Kind::Poll => "Poll",
            Kind::Event => "Event",
            Kind::Call => "Call",
            Kind::ViewOnce => "View once message: open it on your phone",
            Kind::Deleted => "This message was deleted",
            Kind::Unsupported => "Message not supported yet",
        }
    }
}

/// Delivery state of an outgoing message. Ticks only move forward, and only
/// on real evidence from WhatsApp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Saved locally, not handed to WhatsApp yet.
    Queued = 0,
    /// WhatsApp's server accepted it.
    Sent = 1,
    Delivered = 2,
    Read = 3,
    Played = 4,
    /// WhatsApp clearly rejected it.
    Failed = 10,
    /// Handed off but no outcome came back: never retried silently.
    Unknown = 11,
}

impl Status {
    pub fn from_i64(v: i64) -> Status {
        match v {
            0 => Status::Queued,
            1 => Status::Sent,
            2 => Status::Delivered,
            3 => Status::Read,
            4 => Status::Played,
            10 => Status::Failed,
            _ => Status::Unknown,
        }
    }

    /// Whether moving from `self` to `next` is allowed. Receipts can arrive
    /// out of order, so an older receipt must never move a tick backwards.
    pub fn can_advance_to(self, next: Status) -> bool {
        match (self, next) {
            (a, b) if a == b => false,
            // A real receipt resolves a failed or uncertain send.
            (Status::Failed | Status::Unknown, b) => b >= Status::Sent && b <= Status::Played,
            (_, Status::Failed | Status::Unknown) => self == Status::Queued,
            (a, b) => b > a,
        }
    }
}

/// A phone number as typed ("+91 98765-43210", "(555) 123 4567") reduced to
/// the digits WhatsApp wants, with the country code. None if it can't be one.
pub fn phone_digits(input: &str) -> Option<String> {
    let mut digits = String::new();
    for (i, c) in input.trim().chars().enumerate() {
        match c {
            '0'..='9' => digits.push(c),
            '+' if i == 0 => {}
            ' ' | '-' | '(' | ')' | '.' => {}
            _ => return None,
        }
    }
    (7..=15).contains(&digits.len()).then_some(digits)
}

/// An 8-character linking code split for reading: "ABCD-EFGH".
pub fn format_pair_code(code: &str) -> String {
    if code.len() == 8 && code.is_ascii() {
        format!("{}-{}", &code[..4], &code[4..])
    } else {
        code.to_owned()
    }
}

/// Connection state shown in the UI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// Starting up, nothing known yet.
    Starting,
    /// Not linked: show the QR code (and the phone-code option).
    Pairing { qr: Option<String> },
    /// Linked and talking to WhatsApp.
    Online,
    /// Linked, but the connection is down. Cached chats stay usable.
    Offline,
}

/// Small fields used by a chat row. Download keys stay in the adapter.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub album: Option<String>,
    pub filename: Option<String>,
    pub size: Option<u64>,
    pub seconds: Option<u32>,
    /// A video's own small picture, and whether it's a GIF.
    pub thumbnail: Option<std::sync::Arc<[u8]>>,
    pub gif: bool,
    /// Its width and height, as the message claims.
    pub shape: Option<(u32, u32)>,
    /// There's an HD copy, loaded when it's opened.
    pub hd: bool,
    pub waveform: Vec<u8>,
    pub link: Option<LinkCard>,
    /// A text Status post's background, as 0xAARRGGBB.
    pub background: Option<u32>,
    /// A business message's title, footer, buttons and list.
    pub interactive: Option<Interactive>,
    /// The contacts a message shares.
    pub contacts: Vec<SharedContact>,
}

/// A contact someone sent.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SharedContact {
    pub name: String,
    pub phones: Vec<Phone>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Phone {
    pub number: String,
    /// Their WhatsApp number, if the card says they use it.
    pub waid: Option<String>,
}

/// The parts of a business message around its text.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Interactive {
    pub header: Option<String>,
    pub footer: Option<String>,
    pub buttons: Vec<Button>,
    pub list: Option<List>,
}

impl Interactive {
    pub fn is_empty(&self) -> bool {
        *self == Interactive::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
    pub label: String,
    pub action: ButtonAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ButtonAction {
    /// Answers the message. `index` is its place among the sender's buttons.
    Reply {
        id: String,
        index: u32,
    },
    Url(String),
    Call(String),
    Copy(String),
    /// Something only the phone can do.
    Other,
}

/// A menu to choose one row from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct List {
    pub label: String,
    pub sections: Vec<Section>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub title: String,
    pub rows: Vec<ListRow>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListRow {
    pub id: String,
    pub title: String,
    pub description: String,
}

/// A kind of business message a plugin can add to the + menu.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ComposeKind {
    Template,
    List,
    Buttons,
}

/// A business message being written: what the form holds. A kind ignores the
/// parts it doesn't have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Composed {
    pub kind: ComposeKind,
    /// A template's header or a list's title.
    pub header: String,
    pub body: String,
    pub footer: String,
    pub buttons: Vec<ComposedButton>,
    /// The text of the button that opens a list.
    pub list_label: String,
    pub sections: Vec<ComposedSection>,
}

/// What pressing a button being written will do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ComposedAction {
    Reply,
    Link,
    Call,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedButton {
    pub action: ComposedAction,
    pub label: String,
    /// The link or phone number; unused for a reply.
    pub target: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposedSection {
    pub title: String,
    /// Each row's title and description.
    pub rows: Vec<(String, String)>,
}

/// What the user picked to answer a business message with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyPick {
    Button(usize),
    Row { section: usize, row: usize },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkCard {
    pub url: String,
    pub host: String,
    pub title: String,
    pub description: String,
    pub thumbnail: Option<std::sync::Arc<[u8]>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_only_move_forward() {
        assert!(Status::Sent.can_advance_to(Status::Delivered));
        assert!(Status::Delivered.can_advance_to(Status::Read));
        assert!(!Status::Read.can_advance_to(Status::Delivered));
        assert!(!Status::Read.can_advance_to(Status::Read));
    }

    #[test]
    fn uncertain_sends_resolve_only_on_evidence() {
        assert!(Status::Unknown.can_advance_to(Status::Delivered));
        assert!(!Status::Unknown.can_advance_to(Status::Queued));
        assert!(!Status::Delivered.can_advance_to(Status::Unknown));
        assert!(Status::Queued.can_advance_to(Status::Unknown));
    }

    #[test]
    fn kind_round_trips() {
        for k in [
            Kind::Text,
            Kind::Voice,
            Kind::Event,
            Kind::Call,
            Kind::Deleted,
            Kind::Unsupported,
        ] {
            assert_eq!(Kind::parse(k.as_str()), k);
        }
    }

    #[test]
    fn phone_numbers_are_cleaned_up() {
        assert_eq!(
            phone_digits("+91 98765-43210").as_deref(),
            Some("919876543210")
        );
        assert_eq!(
            phone_digits(" (555) 123.4567 ").as_deref(),
            Some("5551234567")
        );
        assert_eq!(phone_digits("12345"), None);
        assert_eq!(phone_digits("+1 555 abc 4567"), None);
        assert_eq!(phone_digits("91+9876543210"), None);
        assert_eq!(phone_digits("1234567890123456"), None);
    }

    #[test]
    fn pair_codes_are_split_in_two() {
        assert_eq!(format_pair_code("ABCD1234"), "ABCD-1234");
        assert_eq!(format_pair_code("ABC"), "ABC");
    }
}
