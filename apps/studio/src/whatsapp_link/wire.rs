//! Bounded private pipe protocol. Pairing carries only the explicitly reviewed
//! number and transient approval code or QR bitmap. Saved credentials and
//! readable linked identities stay in the held companion store.
use std::io::{self, Read, Write};

#[path = "wire_group_info.rs"]
mod wire_group_info;
pub(crate) use wire_group_info::{
    GroupEditingReview, GroupInfoData, GroupInfoRequest, GroupInviteRequest,
    GroupJoinRequestsOffer, GroupJoinRequestsOutcome, GroupJoinRequestsQuery,
    GroupJoinRequestsReply, GroupLeaveOutcome, GroupLeaveRequest, GroupMemberAddMode,
    GroupMemberAddReview, GroupMemberAddStatus, GroupMemberChange, GroupMemberOutcome,
    GroupMemberRequest, GroupNameEdit, GroupPropertyChange, GroupPropertyKind,
    GroupPropertyOutcome, GroupPropertyRequest, INVITE_PREVIEW_NS, INVITE_URL_PREFIX, InviteLink,
    MAX_GROUP_DESCRIPTION, MAX_GROUP_ROSTER, MAX_JOIN_REQUESTS, RosterMember, RosterRole,
    join_requests_expiry, join_requests_remaining, member_review_live, valid_group_description,
    valid_invite_code,
};

#[path = "wire_read_privacy.rs"]
mod wire_read_privacy;
pub(crate) use wire_read_privacy::{
    LastSeenAudience, OnlineAudience, ReadPrivacyAccess, ReadPrivacyChange,
    ReadPrivacyChangeOutcome, ReadPrivacyChangeReply, ReadPrivacyKind, ReadPrivacyObservation,
    ReadPrivacyQuery, ReadPrivacyReply, ReadPrivacyResult, ReadPrivacyValue, VisibilityObservation,
};

#[path = "wire_phone_lookup.rs"]
mod wire_phone_lookup;
pub(crate) use wire_phone_lookup::{PhoneOutcome, PhoneQuery, PhoneRoute, phone_digits};

#[path = "wire_group_create.rs"]
mod wire_group_create;
pub(crate) use wire_group_create::{
    CreateGroupRequest, CreatedGroupRoute, GroupCreateOutcome, MAX_NEW_GROUP_NAME, NewGroupMember,
    new_group_name_valid,
};

pub(crate) use wire_group_info::MEMBER_REVIEW_NS;

#[path = "wire_poll_vote.rs"]
mod wire_poll_vote;
pub(crate) use wire_poll_vote::{PollVoteCommand, PollVoteOutcome, PollVoteReply, PollVoteTarget};

#[path = "wire_contact_card.rs"]
mod wire_contact_card;
pub(crate) use wire_contact_card::{
    CONTACT_CARD_CAPACITY, CONTACT_CARD_LIFE_NS, ContactCardDetails, ContactCardNotice,
    ContactCardQuery, ContactCardReply, valid_card_name,
};

#[path = "wire_pair_phone.rs"]
mod wire_pair_phone;
pub(crate) use wire_pair_phone::{OwnPhone, PhoneCode, PhonePairEnd};

#[path = "wire_blocked_contacts.rs"]
mod wire_blocked_contacts;
pub(crate) use wire_blocked_contacts::{
    BlockedContactsOutcome, BlockedContactsQuery, BlockedContactsReply, BlockedContactsView,
    MAX_BLOCKED_CONTACTS, blocked_contacts_remaining,
};

#[path = "wire_own_display_name.rs"]
mod wire_own_display_name;
pub(crate) use wire_own_display_name::{
    DisplayNameAccess, DisplayNameAction, DisplayNameOutcome, DisplayNameReply, DisplayNameRequest,
    DisplayNameSnapshot, DisplayNameTicket, MAX_DISPLAY_NAME, valid_display_name,
};

#[path = "wire_reaction_details.rs"]
mod wire_reaction_details;
pub(crate) use wire_reaction_details::{
    ReactionActorBindings, ReactionActorReply, ReactionActorRequest, ReactionActorTicket,
};

#[path = "wire_content_share.rs"]
mod wire_content_share;
pub(crate) use wire_content_share::{
    ContentShareBody, ContentShareCommand, ContentShareReply, ContentShareTicket, OutgoingContact,
    OwnForward, content_share_remaining,
};

#[path = "../../../../backend/src/whatsapp_text/link_preview_text.rs"]
pub(crate) mod link_preview_lexical;
#[path = "wire_link_preview.rs"]
mod wire_link_preview;
pub(crate) use wire_link_preview::LinkPreview;

#[path = "wire_call_observation.rs"]
mod wire_call_observation;
pub(crate) use wire_call_observation::{CALL_MAILBOX, CallObservation, CallOutcome};
#[path = "wire_pin_observation.rs"]
mod wire_pin_observation;
#[allow(unused_imports, reason = "worker owns the observation capacity")]
pub(crate) use wire_pin_observation::PIN_OBSERVATIONS;
pub(crate) use wire_pin_observation::{PinObservation, PinObservedAction};

#[path = "wire_shared_wallpaper.rs"]
mod wire_shared_wallpaper;
pub(crate) use wire_shared_wallpaper::{MAX_SHARED_WALLPAPERS, SharedWallpaper};
#[path = "wire_direct_timer.rs"]
mod wire_direct_timer;
pub(crate) use wire_direct_timer::{DirectTimer, DirectTimerMode, MAX_DIRECT_TIMERS};

#[path = "wire_device_inventory.rs"]
mod wire_device_inventory;
pub(crate) use wire_device_inventory::{
    DeviceInventoryQuery, DeviceInventoryReply, DeviceSnapshot,
};

pub(crate) const MAX_DEVICE_ENTRIES: u8 = 32;

#[path = "wire_contact_about.rs"]
mod wire_contact_about;
pub(crate) use wire_contact_about::{
    ContactAboutReply, ContactAboutRequest, ContactAboutSnapshot, ContactAboutTicket,
};

#[path = "wire_link_end.rs"]
mod wire_link_end;
pub(crate) use wire_link_end::LinkEnd;

const START: &[u8] = b"wasabi-studio-link/91\0";

// A reserved private route: peer == the authenticated account tag.
pub(crate) const SELF_CHAT_TITLE: &str = "Message yourself";

// Read and open are available without send authority. This capability
// contains only a sealed own PN, never either readable account address.
#[derive(Clone)]
pub(crate) struct SelfChatOffer {
    pub(crate) capsule: Vec<u8>,
    pub(crate) can_send: bool,
}

pub(crate) enum LinkIntent {
    Pair,
    Reconnect,
    PairPhone(OwnPhone),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkMode {
    Qr,
    Reconnect,
    Phone,
}

impl LinkIntent {
    pub(crate) fn mode(&self) -> LinkMode {
        match self {
            Self::Pair => LinkMode::Qr,
            Self::Reconnect => LinkMode::Reconnect,
            Self::PairPhone(_) => LinkMode::Phone,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Binding(pub(crate) [u8; 48]);

impl Binding {
    pub(crate) const LEN: usize = 48;
}

impl Default for Binding {
    fn default() -> Self {
        Self([0; Self::LEN])
    }
}

pub(crate) struct Start {
    pub(crate) intent: LinkIntent,
    pub(crate) binding: Binding,
}

impl Start {
    #[allow(
        dead_code,
        reason = "Studio produces the startup record; only the isolated worker reads it"
    )]
    pub(crate) fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut prefix = [0; START.len()];
        input.read_exact(&mut prefix)?;
        if prefix != START {
            return Err(invalid());
        }
        let tag = array::<1>(input)?[0];
        let binding = Binding(array(input)?);
        if binding.0 == [0; Binding::LEN] {
            return Err(invalid());
        }
        let intent = match tag {
            1 => LinkIntent::Pair,
            2 => LinkIntent::Reconnect,
            3 => LinkIntent::PairPhone(OwnPhone::read(input)?),
            _ => return Err(invalid()),
        };
        Ok(Self { intent, binding })
    }

    #[allow(dead_code, reason = "only Studio writes the startup record")]
    pub(crate) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if self.binding.0 == [0; Binding::LEN] {
            return Err(invalid());
        }
        output.write_all(START)?;
        output.write_all(&[match self.intent.mode() {
            LinkMode::Qr => 1,
            LinkMode::Reconnect => 2,
            LinkMode::Phone => 3,
        }])?;
        output.write_all(&self.binding.0)?;
        if let LinkIntent::PairPhone(number) = &self.intent {
            number.write(output)?;
        }
        output.flush()
    }
}
pub(crate) const MAX_QR_MS: u32 = 120_000;
pub(crate) const MAX_TEXT: usize = 16_384;
pub(crate) const MAX_BATCH: usize = 400;
pub(crate) const MAX_BYTES: usize = 4 * 1024 * 1024;
pub(crate) type Scope = [u8; 32];

#[derive(Clone)]
pub(crate) struct GroupAuthor {
    pub(crate) actor: Scope,
    pub(crate) label: Option<String>,
}

pub(crate) const MAX_DECLARED_MEDIA: u64 = 2_147_483_648;
pub(crate) const MAX_AUDIO_SECONDS: u32 = 86_400;
pub(crate) const MAX_VOICE_PLAY_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const MAX_VOICE_PLAY_SECONDS: u32 = 120;
pub(crate) const GROUP_VOICE_OUTPUT_NS: u64 = 480_000_000;

pub(crate) fn group_voice_output_live(until_ns: u64) -> bool {
    boot_ns().is_some_and(|now| now < until_ns && until_ns - now <= GROUP_VOICE_OUTPUT_NS)
}

pub(crate) const MAX_VIDEO_SECONDS: u32 = 7_200;
pub(crate) const MAX_DOWNLOAD: usize = 8 * 1024 * 1024;
pub(crate) const MAX_STATIC_STICKER_BYTES: u64 = 512 * 1024;
pub(crate) type MediaKey = (Scope, Scope);

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum MediaKind {
    ImageJpeg = 1,
    ImagePng = 2,
    Pdf = 3,
    AudioOpus = 4,
    VoiceOpus = 5,
    StickerWebp = 6,
    VideoMp4 = 7,
}

impl MediaKind {
    fn is_opus(self) -> bool {
        matches!(self, Self::AudioOpus | Self::VoiceOpus)
    }

    fn valid_duration(self, seconds: u32) -> bool {
        let maximum = match self {
            Self::AudioOpus | Self::VoiceOpus => MAX_AUDIO_SECONDS,
            Self::VideoMp4 => MAX_VIDEO_SECONDS,
            _ => return false,
        };
        (1..=maximum).contains(&seconds)
    }

    pub(crate) fn supports_copy(self, bytes: u64) -> bool {
        let limit = if self == Self::StickerWebp {
            MAX_STATIC_STICKER_BYTES
        } else {
            MAX_DOWNLOAD as u64
        };
        (1..=limit).contains(&bytes)
    }

    fn read(value: u8) -> io::Result<Self> {
        match value {
            1 => Ok(Self::ImageJpeg),
            2 => Ok(Self::ImagePng),
            3 => Ok(Self::Pdf),
            4 => Ok(Self::AudioOpus),
            5 => Ok(Self::VoiceOpus),
            6 => Ok(Self::StickerWebp),
            7 => Ok(Self::VideoMp4),
            _ => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum MediaPurpose {
    Save = 0,
    ViewPng = 1,
    PlayVoice = 2,
}

impl MediaPurpose {
    fn read(value: u8) -> io::Result<Self> {
        match value {
            0 => Ok(Self::Save),
            1 => Ok(Self::ViewPng),
            2 => Ok(Self::PlayVoice),
            _ => Err(invalid()),
        }
    }

    fn allows(self, lookup: MediaLookup) -> bool {
        lookup.valid()
            && match self {
                Self::Save => true,
                Self::ViewPng => lookup.kind == MediaKind::ImagePng,
                Self::PlayVoice => {
                    lookup.kind == MediaKind::VoiceOpus
                        && (1..=MAX_VOICE_PLAY_BYTES).contains(&lookup.bytes)
                }
            }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct MediaLookup {
    pub(crate) key: MediaKey,
    pub(crate) kind: MediaKind,
    pub(crate) bytes: u64,
}

impl MediaLookup {
    fn valid(self) -> bool {
        valid_media_key(&self.key) && self.kind.supports_copy(self.bytes)
    }
}

fn valid_media_key((peer, event): &MediaKey) -> bool {
    *peer != [0; 32] && *event != [0; 32]
}

#[derive(Clone, Copy)]
pub(crate) struct DeclaredMedia {
    pub(crate) kind: MediaKind,
    pub(crate) byte_size: Option<u64>,
    pub(crate) duration_seconds: Option<u32>,
}

impl DeclaredMedia {
    fn valid(self, has_caption: bool) -> bool {
        self.byte_size
            .is_none_or(|n| (1..=MAX_DECLARED_MEDIA).contains(&n))
            && self
                .duration_seconds
                .is_none_or(|seconds| self.kind.valid_duration(seconds))
            && (!(self.kind.is_opus() || self.kind == MediaKind::StickerWebp) || !has_caption)
            && (self.kind != MediaKind::StickerWebp
                || self.byte_size.is_none_or(|n| self.kind.supports_copy(n)))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) outgoing: bool,
    pub(crate) key: Scope,
}

pub(crate) const MAX_STAR_CHANGES: usize = 64;

#[derive(Clone, Copy)]
pub(crate) struct StarChange {
    pub(crate) peer: Scope,
    pub(crate) target: Target,
    pub(crate) version_ms: i64,
    pub(crate) starred: bool,
    pub(crate) group_own: bool,
}

impl StarChange {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.target.key != [0; 32]
            && self.version_ms > 0
            && (!self.group_own || self.target.outgoing)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let peer = array(input)?;
        let target = read_target(input)?.ok_or_else(invalid)?;
        let version_ms = i64::from_be_bytes(array(input)?);
        let flags = array::<1>(input)?[0];
        if flags & !3 != 0 {
            return Err(invalid());
        }
        let row = Self {
            peer,
            target,
            version_ms,
            starred: flags & 1 != 0,
            group_own: flags & 2 != 0,
        };
        if !row.valid() {
            return Err(invalid());
        }
        Ok(row)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.peer)?;
        write_target(output, Some(self.target))?;
        output.write_all(&self.version_ms.to_be_bytes())?;
        output.write_all(&[u8::from(self.starred) | (u8::from(self.group_own) << 1)])
    }
}

pub(crate) const MAX_INBOX_CHANGES: usize = 64;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ObservedField {
    Archive = 1,
    Pin = 2,
    Mute = 3,
    Read = 4,
}

#[derive(Clone, Copy)]
pub(crate) struct InboxObservation {
    pub(crate) peer: Scope,
    pub(crate) group: bool,
    pub(crate) field: ObservedField,
    pub(crate) version_ms: i64,
    pub(crate) enabled: bool,
    pub(crate) mute_until_ms: Option<i64>,
}

impl InboxObservation {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.version_ms > 0
            && self.mute_until_ms.is_none_or(|until| {
                self.field == ObservedField::Mute && self.enabled && (until == -1 || until > 0)
            })
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let peer = array(input)?;
        let [group, field, enabled] = array(input)?;
        let field = match field {
            1 => ObservedField::Archive,
            2 => ObservedField::Pin,
            3 => ObservedField::Mute,
            4 => ObservedField::Read,
            _ => return Err(invalid()),
        };
        let version_ms = i64::from_be_bytes(array(input)?);
        let until = i64::from_be_bytes(array(input)?);
        let row = Self {
            peer,
            group: group == 1,
            field,
            version_ms,
            enabled: enabled == 1,
            mute_until_ms: (until != 0).then_some(until),
        };
        if group > 1 || enabled > 1 || !row.valid() {
            return Err(invalid());
        }
        Ok(row)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.peer)?;
        output.write_all(&[
            u8::from(self.group),
            self.field as u8,
            u8::from(self.enabled),
        ])?;
        output.write_all(&self.version_ms.to_be_bytes())?;
        output.write_all(&self.mute_until_ms.unwrap_or(0).to_be_bytes())
    }
}

#[derive(Clone)]
pub(crate) struct Reference {
    pub(crate) identity: Scope,
    pub(crate) quote: Option<Target>,
    pub(crate) reply_capsule: Option<Vec<u8>>,
    pub(crate) forwarded: bool,
}

#[derive(Clone)]
pub(crate) struct Reaction {
    pub(crate) peer: Scope,
    pub(crate) event: Scope,
    pub(crate) group: bool,
    pub(crate) actor: Scope,
    pub(crate) target: Target,
    pub(crate) server_ms: i64,
    pub(crate) authored_ms: i64,
    pub(crate) glyph: u8,
}

pub(crate) const REACTION_CHARGE: usize = 160;

fn read_target(input: &mut impl Read) -> io::Result<Option<Target>> {
    let kind = array::<1>(input)?[0];
    match kind {
        0 => Ok(None),
        1 | 2 => {
            let key = array(input)?;
            if key == [0; 32] {
                return Err(invalid());
            }
            Ok(Some(Target {
                outgoing: kind == 2,
                key,
            }))
        }
        _ => Err(invalid()),
    }
}

fn write_target(output: &mut impl Write, target: Option<Target>) -> io::Result<()> {
    if let Some(target) = target {
        if target.key == [0; 32] {
            return Err(invalid());
        }
        output.write_all(&[if target.outgoing { 2 } else { 1 }])?;
        output.write_all(&target.key)
    } else {
        output.write_all(&[0])
    }
}

fn read_reference(input: &mut impl Read, budget: &mut usize) -> io::Result<Option<Reference>> {
    match array::<1>(input)?[0] {
        0 => Ok(None),
        1 => {
            *budget = budget.checked_sub(69).ok_or_else(invalid)?;
            let identity = array(input)?;
            let forwarded = match array::<1>(input)?[0] {
                0 => false,
                1 => true,
                _ => return Err(invalid()),
            };
            let quote = read_target(input)?;
            let cap = bytes(input, 0, 156, budget)?;
            if identity == [0; 32] || (!cap.is_empty() && cap.len() < 29) {
                return Err(invalid());
            }
            Ok(Some(Reference {
                identity,
                quote,
                reply_capsule: (!cap.is_empty()).then_some(cap),
                forwarded,
            }))
        }
        _ => Err(invalid()),
    }
}

fn write_reference(output: &mut impl Write, reference: Option<&Reference>) -> io::Result<()> {
    if let Some(reference) = reference {
        if reference.identity == [0; 32]
            || reference
                .reply_capsule
                .as_ref()
                .is_some_and(|cap| !(29..=156).contains(&cap.len()))
        {
            return Err(invalid());
        }
        output.write_all(&[1])?;
        output.write_all(&reference.identity)?;
        output.write_all(&[u8::from(reference.forwarded)])?;
        write_target(output, reference.quote)?;
        write_bytes(
            output,
            reference.reply_capsule.as_deref().unwrap_or_default(),
        )
    } else {
        output.write_all(&[0])
    }
}

impl Reaction {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.event != [0; 32]
            && self.actor != [0; 32]
            && self.target.key != [0; 32]
            && self.server_ms > 0
            && self.authored_ms > 0
            && self.glyph <= 8
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let peer = array(input)?;
        let event = array(input)?;
        let group = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let actor = array(input)?;
        let target = read_target(input)?.ok_or_else(invalid)?;
        let server_ms = i64::from_be_bytes(array(input)?);
        let authored_ms = i64::from_be_bytes(array(input)?);
        let glyph = array::<1>(input)?[0];
        let reaction = Self {
            peer,
            event,
            group,
            actor,
            target,
            server_ms,
            authored_ms,
            glyph,
        };
        if !reaction.valid() {
            return Err(invalid());
        }
        Ok(reaction)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.peer)?;
        output.write_all(&self.event)?;
        output.write_all(&[u8::from(self.group)])?;
        output.write_all(&self.actor)?;
        write_target(output, Some(self.target))?;
        output.write_all(&self.server_ms.to_be_bytes())?;
        output.write_all(&self.authored_ms.to_be_bytes())?;
        output.write_all(&[self.glyph])
    }
}

#[derive(Clone)]
pub(crate) enum MutationAction {
    Edit(String),
    Revoke,
    RemovedForMe,
}

#[derive(Clone)]
pub(crate) struct Mutation {
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) target: Scope,
    pub(crate) group: bool,
    pub(crate) own: bool,
    pub(crate) device_revoke: bool,
    // Exact original-author key; the flag only permits a pending live tombstone.
    pub(crate) group_echo_target: Option<(Scope, bool)>,
    pub(crate) server_ms: i64,
    pub(crate) authored_ms: i64,
    pub(crate) action: MutationAction,
}

const MUTATION_CHARGE: usize = 120;

impl Mutation {
    pub(crate) fn charge(&self) -> usize {
        MUTATION_CHARGE
            + 32 * usize::from(self.group_echo_target.is_some())
            + match &self.action {
                MutationAction::Edit(body) => body.len(),
                MutationAction::Revoke | MutationAction::RemovedForMe => 0,
            }
    }

    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.key != [0; 32]
            && self.target != [0; 32]
            && (!self.own || !self.group || matches!(&self.action, MutationAction::Revoke))
            && (!self.device_revoke
                || (self.own && !self.group && matches!(&self.action, MutationAction::Revoke)))
            && self.group_echo_target.is_none_or(|(key, _)| {
                self.own
                    && self.group
                    && key != self.target
                    && key != [0; 32]
                    && matches!(&self.action, MutationAction::Revoke)
            })
            && self.server_ms > 0
            && self.authored_ms > 0
            && self.authored_ms <= self.server_ms.saturating_add(600_000)
            && match &self.action {
                MutationAction::Edit(text) => valid_text(text),
                MutationAction::Revoke => true,
                MutationAction::RemovedForMe => !self.group && self.server_ms == self.authored_ms,
            }
    }

    fn read(input: &mut impl Read, budget: &mut usize) -> io::Result<Self> {
        *budget = budget.checked_sub(MUTATION_CHARGE).ok_or_else(invalid)?;
        let peer = array(input)?;
        let key = array(input)?;
        let target = array(input)?;
        let group = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let (own, device_revoke, group_echo_target) = match array::<1>(input)?[0] {
            0 => (false, false, None),
            1 => (true, false, None),
            2 => (true, true, None),
            tag @ (3 | 4) => {
                *budget = budget.checked_sub(32).ok_or_else(invalid)?;
                (true, false, Some((array(input)?, tag == 4)))
            }
            _ => return Err(invalid()),
        };
        let server_ms = i64::from_be_bytes(array(input)?);
        let authored_ms = i64::from_be_bytes(array(input)?);
        let action = match array::<1>(input)?[0] {
            1 => MutationAction::Edit(
                String::from_utf8(bytes(input, 1, MAX_TEXT, budget)?).map_err(|_| invalid())?,
            ),
            2 => MutationAction::Revoke,
            3 => MutationAction::RemovedForMe,
            _ => return Err(invalid()),
        };
        let event = Self {
            peer,
            key,
            target,
            group,
            own,
            device_revoke,
            group_echo_target,
            server_ms,
            authored_ms,
            action,
        };
        if !event.valid() {
            return Err(invalid());
        }
        Ok(event)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.peer)?;
        output.write_all(&self.key)?;
        output.write_all(&self.target)?;
        output.write_all(&[
            u8::from(self.group),
            if let Some((_, pending)) = self.group_echo_target {
                3 + u8::from(pending)
            } else if self.device_revoke {
                2
            } else {
                u8::from(self.own)
            },
        ])?;
        if let Some((target, _)) = self.group_echo_target {
            output.write_all(&target)?;
        }
        output.write_all(&self.server_ms.to_be_bytes())?;
        output.write_all(&self.authored_ms.to_be_bytes())?;
        match &self.action {
            MutationAction::Edit(text) => {
                output.write_all(&[1])?;
                write_bytes(output, text.as_bytes())
            }
            MutationAction::Revoke => output.write_all(&[2]),
            MutationAction::RemovedForMe => output.write_all(&[3]),
        }
    }
}

pub(crate) const POLL_QUESTION: usize = 384;
pub(crate) const POLL_OPTION: usize = 160;
pub(crate) const POLL_OPTIONS: usize = 12;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Poll {
    pub(crate) question: String,
    pub(crate) options: Vec<String>,
    pub(crate) selectable: u8,
}

impl Poll {
    pub(crate) fn valid(&self) -> bool {
        fn valid(value: &str, max: usize) -> bool {
            !value.is_empty() && value.len()<=max && value.trim()==value
                && !value.chars().any(|ch|ch.is_control() || matches!(ch,
                    '\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        }
        (2..=POLL_OPTIONS).contains(&self.options.len())
            && (1..=self.options.len()).contains(&usize::from(self.selectable))
            && valid(&self.question, POLL_QUESTION)
            && self
                .options
                .iter()
                .enumerate()
                .all(|(i, label)| valid(label, POLL_OPTION) && !self.options[..i].contains(label))
    }
    fn charge(&self) -> usize {
        8 + self.question.len()
            + self
                .options
                .iter()
                .map(|label| label.len() + 4)
                .sum::<usize>()
    }
    fn read(input: &mut impl Read, budget: &mut usize) -> io::Result<Option<Self>> {
        match array::<1>(input)?[0] {
            0 => Ok(None),
            1 => {
                let selectable = array::<1>(input)?[0];
                let count = usize::from(array::<1>(input)?[0]);
                if !(2..=POLL_OPTIONS).contains(&count) {
                    return Err(invalid());
                }
                *budget = budget.checked_sub(8 + 4 * count).ok_or_else(invalid)?;
                let question = String::from_utf8(bytes(input, 1, POLL_QUESTION, budget)?)
                    .map_err(|_| invalid())?;
                let mut options = Vec::with_capacity(count);
                for _ in 0..count {
                    options.push(
                        String::from_utf8(bytes(input, 1, POLL_OPTION, budget)?)
                            .map_err(|_| invalid())?,
                    );
                }
                let poll = Self {
                    question,
                    options,
                    selectable,
                };
                poll.valid().then_some(Some(poll)).ok_or_else(invalid)
            }
            _ => Err(invalid()),
        }
    }
    fn write(value: Option<&Self>, output: &mut impl Write) -> io::Result<()> {
        let Some(poll) = value else {
            return output.write_all(&[0]);
        };
        if !poll.valid() {
            return Err(invalid());
        }
        output.write_all(&[1, poll.selectable, poll.options.len() as u8])?;
        write_bytes(output, poll.question.as_bytes())?;
        for option in &poll.options {
            write_bytes(output, option.as_bytes())?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Location {
    pub(crate) latitude_e5: i32,
    pub(crate) longitude_e5: i32,
}

impl Location {
    pub(crate) fn valid(self) -> bool {
        (-9_000_000..=9_000_000).contains(&self.latitude_e5)
            && (-18_000_000..=18_000_000).contains(&self.longitude_e5)
    }
}

const TEXT_CHARGE: usize = 100; // includes echo, location, preview and mention tags

#[derive(Clone, Copy)]
pub(crate) struct DirectEcho {
    // The Text's primary key is always the exact PN recipient proof.
    // Only this very stanza can supply its LID alternate.
    pub(crate) lid: Option<(Scope, Scope)>,
    pub(crate) other_device: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct GroupDeviceEcho {
    pub(crate) authority: Scope, // current worker proof; not persisted
    pub(crate) authored_key: Scope,
}

#[derive(Clone)]
pub(crate) struct Text {
    pub(crate) peer: Scope,
    pub(crate) event: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) label: String,
    pub(crate) group_author: Option<GroupAuthor>,
    pub(crate) mentioned_you: bool,
    pub(crate) attachment: Option<DeclaredMedia>,
    pub(crate) poll: Option<Poll>,
    pub(crate) location: Option<Location>,
    pub(crate) link_preview: Option<LinkPreview>,
    pub(crate) reference: Option<Reference>,
    pub(crate) direct_echo: Option<DirectEcho>,
    pub(crate) group_echo: Option<GroupDeviceEcho>,
    pub(crate) at_ms: i64,
    pub(crate) body: String,
}

impl Text {
    pub(crate) fn charge(&self) -> usize {
        let author = self
            .group_author
            .as_ref()
            .map_or(0, |a| 32 + a.label.as_ref().map_or(0, String::len));
        let reference = self
            .reference
            .as_ref()
            .map_or(0, |r| 69 + r.reply_capsule.as_ref().map_or(0, Vec::len));
        self.route.len()
            + self.label.len()
            + self.body.len()
            + TEXT_CHARGE
            + author
            + reference
            + self.poll.as_ref().map_or(0, Poll::charge)
            + self.location.map_or(0, |_| 8)
            + self.link_preview.as_ref().map_or(0, LinkPreview::charge)
            + if self.direct_echo.is_some_and(|echo| echo.lid.is_some())
                || self.group_echo.is_some()
            {
                64
            } else {
                0
            }
    }

    fn content_valid(&self) -> bool {
        if self.mentioned_you
            && (self.group_author.is_none()
                || self.direct_echo.is_some()
                || self.group_echo.is_some()
                || self.attachment.is_some()
                || self.poll.is_some()
                || self.location.is_some()
                || self.link_preview.is_some()
                || !self
                    .reference
                    .as_ref()
                    .is_some_and(|r| r.identity != [0; 32] && !r.forwarded && r.quote.is_none()))
        {
            return false;
        }
        if self.direct_echo.is_some() || self.group_echo.is_some() {
            return !(self.direct_echo.is_some() && self.group_echo.is_some())
                && self.route.is_empty()
                && self.label.is_empty()
                && self.group_author.is_none()
                && self.attachment.is_none()
                && self.poll.is_none()
                && self.location.is_none()
                && self.link_preview.is_none()
                && self.reference.is_none()
                && valid_text(&self.body)
                && self
                    .direct_echo
                    .and_then(|echo| echo.lid)
                    .is_none_or(|(peer, key)| {
                        peer != [0; 32] && key != [0; 32] && peer != self.peer && key != self.event
                    })
                && self.group_echo.is_none_or(|echo| {
                    echo.authority != [0; 32]
                        && echo.authored_key != [0; 32]
                        && echo.authored_key != self.event
                });
        }
        if !(29..=96).contains(&self.route.len()) {
            return false;
        }
        if let Some(preview) = &self.link_preview {
            return self.location.is_none()
                && self.attachment.is_none()
                && self.poll.is_none()
                && valid_text(&self.body)
                && preview.belongs_to(&self.body)
                && self
                    .reference
                    .as_ref()
                    .is_some_and(|r| r.identity != [0; 32] && !r.forwarded && r.quote.is_none());
        }
        if let Some(location) = self.location {
            return location.valid()
                && self.attachment.is_none()
                && self.poll.is_none()
                && self.body.is_empty()
                && self.reference.as_ref().is_some_and(|r| {
                    r.quote.is_none() && r.reply_capsule.is_none() && !r.forwarded
                });
        }
        if let Some(poll) = &self.poll {
            return poll.valid()
                && self.attachment.is_none()
                && self.body.is_empty()
                && self.reference.as_ref().is_some_and(|reference| {
                    reference.quote.is_none()
                        && reference.reply_capsule.is_none()
                        && !reference.forwarded
                });
        }
        valid_text(&self.body) || self.attachment.is_some() && self.body.is_empty()
    }
}

pub(crate) type Attempt = [u8; 16];

#[derive(Clone, Copy)]
pub(crate) enum SendOutcome {
    Unknown,
    HandedToConnection,
    NotStarted,
}

impl SendOutcome {
    fn tag(self) -> u8 {
        match self {
            Self::Unknown => 0,
            Self::HandedToConnection => 1,
            Self::NotStarted => 2,
        }
    }
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            0 => Ok(Self::Unknown),
            1 => Ok(Self::HandedToConnection),
            2 => Ok(Self::NotStarted),
            _ => Err(invalid()),
        }
    }
}

pub(crate) struct OutQuote {
    pub(crate) identity: Scope,
    pub(crate) capsule: Vec<u8>,
    pub(crate) body: String,
}

impl OutQuote {
    fn valid(&self) -> bool {
        self.identity != [0; 32]
            && (29..=156).contains(&self.capsule.len())
            && valid_text(&self.body)
    }
}

pub(crate) struct GroupDestination {
    pub(crate) observed_subject: Option<String>,
}

impl GroupDestination {
    fn valid(&self) -> bool {
        self.observed_subject.as_ref().is_none_or(|s| {
            (1..=120).contains(&s.len()) && s.trim() == s && !s.chars().any(|c| c.is_control())
        })
    }
}

pub(crate) struct SendText {
    pub(crate) sequence: u64,
    pub(crate) attempt: Attempt,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) body: String,
    pub(crate) quote: Option<OutQuote>,
    // An opaque stored author binding accompanies a group quote only.
    pub(crate) group_quote_actor: Option<Scope>,
    pub(crate) group: Option<GroupDestination>,
}

pub(crate) const MAX_CONTACT_CHANGES: usize = 64;

#[derive(Clone)]
pub(crate) struct SavedContact {
    pub(crate) label: String,
    pub(crate) ending: String,
    pub(crate) route: Vec<u8>,
}

#[derive(Clone)]
pub(crate) struct Contact {
    pub(crate) peer: Scope,
    pub(crate) version_ms: i64,
    pub(crate) saved: Option<SavedContact>,
}

fn read_contacts(input: &mut impl Read) -> io::Result<Frame> {
    let batch = u64::from_be_bytes(array(input)?);
    let count = usize::from(u16::from_be_bytes(array(input)?));
    if batch == 0 || !(1..=MAX_CONTACT_CHANGES).contains(&count) {
        return Err(invalid());
    }
    let mut budget = MAX_CONTACT_CHANGES * 216;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let peer = array(input)?;
        let version_ms = i64::from_be_bytes(array(input)?);
        if peer == [0; 32] || version_ms <= 0 {
            return Err(invalid());
        }
        let saved = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                let ending = array::<4>(input)?;
                if !ending.iter().all(u8::is_ascii_digit) {
                    return Err(invalid());
                }
                let ending = String::from_utf8(ending.to_vec()).map_err(|_| invalid())?;
                let label =
                    String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?;
                let route = bytes(input, 29, 96, &mut budget)?;
                Some(SavedContact {
                    label,
                    ending,
                    route,
                })
            }
            _ => return Err(invalid()),
        };
        rows.push(Contact {
            peer,
            version_ms,
            saved,
        });
    }
    Ok(Frame::ContactBatch { batch, rows })
}

fn write_contacts(out: &mut impl Write, batch: u64, rows: &[Contact]) -> io::Result<()> {
    if batch == 0
        || !(1..=MAX_CONTACT_CHANGES).contains(&rows.len())
        || rows.iter().any(|c| {
            c.peer == [0; 32]
                || c.version_ms <= 0
                || c.saved.as_ref().is_some_and(|r| {
                    !(1..=120).contains(&r.label.len())
                        || r.ending.len() != 4
                        || !r.ending.bytes().all(|b| b.is_ascii_digit())
                        || !(29..=96).contains(&r.route.len())
                })
        })
    {
        return Err(invalid());
    }
    out.write_all(&[13])?;
    out.write_all(&batch.to_be_bytes())?;
    out.write_all(&(rows.len() as u16).to_be_bytes())?;
    for row in rows {
        out.write_all(&row.peer)?;
        out.write_all(&row.version_ms.to_be_bytes())?;
        if let Some(saved) = &row.saved {
            out.write_all(&[1])?;
            out.write_all(saved.ending.as_bytes())?;
            write_bytes(out, saved.label.as_bytes())?;
            write_bytes(out, &saved.route)?;
        } else {
            out.write_all(&[0])?;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) enum GroupFact {
    Subject(String),
    AdminPosting(bool),
    Disappearing(u32),
}

#[derive(Clone)]
pub(crate) struct GroupChange {
    pub(crate) peer: Scope,
    pub(crate) at_ms: i64,
    pub(crate) fact: GroupFact,
}

pub(crate) const MAX_GROUP_CHANGES: usize = 64;

fn read_groups(input: &mut impl Read) -> io::Result<Frame> {
    let batch = u64::from_be_bytes(array(input)?);
    let count = usize::from(u16::from_be_bytes(array(input)?));
    if batch == 0 || !(1..=MAX_GROUP_CHANGES).contains(&count) {
        return Err(invalid());
    }
    let mut budget = MAX_GROUP_CHANGES * 120;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let peer = array(input)?;
        let at_ms = i64::from_be_bytes(array(input)?);
        if peer == [0; 32] || at_ms <= 0 {
            return Err(invalid());
        }
        let fact = match array::<1>(input)?[0] {
            1 => GroupFact::Subject(
                String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?,
            ),
            2 => match array::<1>(input)?[0] {
                0 => GroupFact::AdminPosting(false),
                1 => GroupFact::AdminPosting(true),
                _ => return Err(invalid()),
            },
            3 => {
                let n = u32::from_be_bytes(array(input)?);
                if n > 31_536_000 {
                    return Err(invalid());
                }
                GroupFact::Disappearing(n)
            }
            _ => return Err(invalid()),
        };
        rows.push(GroupChange { peer, at_ms, fact });
    }
    Ok(Frame::GroupBatch { batch, rows })
}

fn write_groups(out: &mut impl Write, batch: u64, rows: &[GroupChange]) -> io::Result<()> {
    if batch == 0 || !(1..=MAX_GROUP_CHANGES).contains(&rows.len()) {
        return Err(invalid());
    }
    out.write_all(&[15])?;
    out.write_all(&batch.to_be_bytes())?;
    out.write_all(&(rows.len() as u16).to_be_bytes())?;
    for row in rows {
        out.write_all(&row.peer)?;
        out.write_all(&row.at_ms.to_be_bytes())?;
        match &row.fact {
            GroupFact::Subject(subject) => {
                out.write_all(&[1])?;
                write_bytes(out, subject.as_bytes())?;
            }
            GroupFact::AdminPosting(value) => out.write_all(&[2, u8::from(*value)])?,
            GroupFact::Disappearing(n) => {
                out.write_all(&[3])?;
                out.write_all(&n.to_be_bytes())?;
            }
        }
    }
    Ok(())
}

pub(crate) const MAX_RECEIPTS: usize = 64;

#[repr(u8)]
#[derive(Clone, Copy)]
pub(crate) enum Evidence {
    Sent = 1,
    Delivered = 2,
    Read = 3,
    GroupAcknowledged = 4,
}

#[derive(Clone)]
pub(crate) struct Receipt {
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) evidence: Evidence,
}

fn read_receipts(input: &mut impl Read) -> io::Result<Frame> {
    let n = usize::from(array::<1>(input)?[0]);
    if !(1..=MAX_RECEIPTS).contains(&n) {
        return Err(invalid());
    }
    let mut rows = Vec::with_capacity(n);
    for _ in 0..n {
        let peer = array(input)?;
        let key = array(input)?;
        if peer == [0; 32] || key == [0; 32] {
            return Err(invalid());
        }
        let evidence = match array::<1>(input)?[0] {
            1 => Evidence::Sent,
            2 => Evidence::Delivered,
            3 => Evidence::Read,
            4 => Evidence::GroupAcknowledged,
            _ => return Err(invalid()),
        };
        rows.push(Receipt {
            peer,
            key,
            evidence,
        });
    }
    Ok(Frame::Receipts(rows))
}

// Shared Linux boot time keeps ephemeral data stale across pipe delays,
// scheduling and suspend, regardless of a user's wall-clock changes.
pub(crate) fn boot_ns() -> Option<u64> {
    use rustix::time::{DynamicClockId, clock_gettime_dynamic};
    let started = clock_gettime_dynamic(DynamicClockId::Boottime).ok()?;
    u64::try_from(started.tv_sec)
        .ok()?
        .checked_mul(1_000_000_000)?
        .checked_add(u64::try_from(started.tv_nsec).ok()?)
}

pub(crate) const MAX_ACTIVITY: usize = 32;
pub(crate) const ACTIVITY_LIFE_NS: u64 = 7_000_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ChatActivity {
    Composing = 1,
    Recording = 2,
}

#[derive(Clone, Copy)]
pub(crate) struct ActiveChat {
    pub(crate) peer: Scope,
    pub(crate) actor: Scope,
    pub(crate) group: bool,
    pub(crate) kind: ChatActivity,
    pub(crate) until_ns: u64,
}

impl ActiveChat {
    fn valid(&self) -> bool {
        self.peer != [0; 32]
            && self.actor != [0; 32]
            && self.until_ns != 0
            && (self.group || self.peer == self.actor)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let peer = array(input)?;
        let actor = array(input)?;
        let group = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let kind = match array::<1>(input)?[0] {
            1 => ChatActivity::Composing,
            2 => ChatActivity::Recording,
            _ => return Err(invalid()),
        };
        let until_ns = u64::from_be_bytes(array(input)?);
        let active = Self {
            peer,
            actor,
            group,
            kind,
            until_ns,
        };
        if !active.valid() {
            return Err(invalid());
        }
        Ok(active)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.peer)?;
        output.write_all(&self.actor)?;
        output.write_all(&[u8::from(self.group), self.kind as u8])?;
        output.write_all(&self.until_ns.to_be_bytes())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Setting {
    Archive(bool),
    Pin(bool),
    MuteUntil(i64),
    MuteIndefinitely,
    Unmute,
    Read(bool),
}

impl Setting {
    fn read(tag: u8, expiry: i64) -> io::Result<Self> {
        match (tag, expiry) {
            (1, 0) => Ok(Self::Archive(true)),
            (2, 0) => Ok(Self::Archive(false)),
            (3, 0) => Ok(Self::Pin(true)),
            (4, 0) => Ok(Self::Pin(false)),
            (5, until) if until > 0 => Ok(Self::MuteUntil(until)),
            (6, 0) => Ok(Self::MuteIndefinitely),
            (7, 0) => Ok(Self::Unmute),
            (8, 0) => Ok(Self::Read(true)),
            (9, 0) => Ok(Self::Read(false)),
            _ => Err(invalid()),
        }
    }

    fn parts(self) -> (u8, i64) {
        match self {
            Self::Archive(true) => (1, 0),
            Self::Archive(false) => (2, 0),
            Self::Pin(true) => (3, 0),
            Self::Pin(false) => (4, 0),
            Self::MuteUntil(until) => (5, until),
            Self::MuteIndefinitely => (6, 0),
            Self::Unmute => (7, 0),
            Self::Read(true) => (8, 0),
            Self::Read(false) => (9, 0),
        }
    }

    fn valid(self) -> bool {
        !matches!(self, Self::MuteUntil(until) if until <= 0)
    }
}

pub(crate) struct SetChat {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) group: bool,
    pub(crate) route: Vec<u8>,
    pub(crate) setting: Setting,
}

impl SetChat {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.setting.valid()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let [group, tag] = array(input)?;
        let setting = Setting::read(tag, i64::from_be_bytes(array(input)?))?;
        let mut budget = 96;
        let route = bytes(input, 29, 96, &mut budget)?;
        let action = Self {
            sequence,
            peer,
            group: group == 1,
            route,
            setting,
        };
        if group > 1 || !action.valid() {
            return Err(invalid());
        }
        Ok(action)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        let (tag, expiry) = self.setting.parts();
        output.write_all(&[u8::from(self.group), tag])?;
        output.write_all(&expiry.to_be_bytes())?;
        write_bytes(output, &self.route)
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum SettingOutcome {
    NotStarted = 1,
    AwaitObservation = 2,
    Unknown = 3,
}

impl SettingOutcome {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::AwaitObservation),
            3 => Ok(Self::Unknown),
            _ => Err(invalid()),
        }
    }
}

pub(crate) struct OwnGroupStar {
    pub(crate) key: Scope,
    pub(crate) capsule: Vec<u8>,
    pub(crate) previous: Option<(i64, bool)>,
    pub(crate) destination: GroupDestination,
}

pub(crate) struct OwnDirectStar {
    pub(crate) key: Scope,
    pub(crate) capsule: Vec<u8>,
    pub(crate) previous: Option<(i64, bool)>,
}

pub(crate) enum StarTarget {
    ReceivedDirect(OutQuote),
    OwnDirect(OwnDirectStar),
    OwnGroup(OwnGroupStar),
}

pub(crate) struct StarCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) proof: StarTarget,
    pub(crate) starred: bool,
}

fn valid_own_star(
    key: Scope,
    capsule: &[u8],
    previous: Option<(i64, bool)>,
    starred: bool,
) -> bool {
    key != [0; 32]
        && (29..=156).contains(&capsule.len())
        && previous.is_none_or(|(at, value)| at > 0 && value != starred)
}

fn read_star_previous(input: &mut impl Read) -> io::Result<Option<(i64, bool)>> {
    let at = i64::from_be_bytes(array(input)?);
    match array::<1>(input)?[0] {
        0 if at == 0 => Ok(None),
        state @ (1 | 2) if at > 0 => Ok(Some((at, state == 2))),
        _ => Err(invalid()),
    }
}

fn write_star_previous(output: &mut impl Write, previous: Option<(i64, bool)>) -> io::Result<()> {
    let (at, state) = previous.map_or((0, 0), |(at, state)| (at, 1 + u8::from(state)));
    output.write_all(&at.to_be_bytes())?;
    output.write_all(&[state])
}

impl StarCommand {
    pub(crate) fn group(&self) -> bool {
        matches!(&self.proof, StarTarget::OwnGroup(_))
    }

    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && match &self.proof {
                StarTarget::ReceivedDirect(proof) => proof.valid(),
                StarTarget::OwnDirect(proof) => {
                    (self.starred || proof.previous.is_some())
                        && valid_own_star(proof.key, &proof.capsule, proof.previous, self.starred)
                }
                StarTarget::OwnGroup(proof) => {
                    proof.destination.valid()
                        && valid_own_star(proof.key, &proof.capsule, proof.previous, self.starred)
                }
            }
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let flags = array::<1>(input)?[0];
        if flags & !7 != 0 || flags & 6 == 6 {
            return Err(invalid());
        }
        let group = flags & 2 != 0;
        let own_direct = flags & 4 != 0;
        let mut budget = 96
            + 156
            + if group {
                120
            } else if own_direct {
                0
            } else {
                MAX_TEXT
            };
        let route = bytes(input, 29, 96, &mut budget)?;
        let key = array(input)?;
        let capsule = bytes(input, 29, 156, &mut budget)?;
        let proof = if group {
            let previous = read_star_previous(input)?;
            let observed_subject = match array::<1>(input)?[0] {
                0 => None,
                1 => Some(
                    String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?,
                ),
                _ => return Err(invalid()),
            };
            StarTarget::OwnGroup(OwnGroupStar {
                key,
                capsule,
                previous,
                destination: GroupDestination { observed_subject },
            })
        } else if own_direct {
            StarTarget::OwnDirect(OwnDirectStar {
                key,
                capsule,
                previous: read_star_previous(input)?,
            })
        } else {
            StarTarget::ReceivedDirect(OutQuote {
                identity: key,
                capsule,
                body: String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                    .map_err(|_| invalid())?,
            })
        };
        let command = Self {
            sequence,
            peer,
            route,
            proof,
            starred: flags & 1 != 0,
        };
        if !command.valid() {
            return Err(invalid());
        }
        Ok(command)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        let own_direct = matches!(&self.proof, StarTarget::OwnDirect(_));
        output.write_all(&[u8::from(self.starred)
            | (u8::from(self.group()) << 1)
            | (u8::from(own_direct) << 2)])?;
        write_bytes(output, &self.route)?;
        match &self.proof {
            StarTarget::ReceivedDirect(proof) => {
                output.write_all(&proof.identity)?;
                write_bytes(output, &proof.capsule)?;
                write_bytes(output, proof.body.as_bytes())
            }
            StarTarget::OwnDirect(proof) => {
                output.write_all(&proof.key)?;
                write_bytes(output, &proof.capsule)?;
                write_star_previous(output, proof.previous)
            }
            StarTarget::OwnGroup(proof) => {
                output.write_all(&proof.key)?;
                write_bytes(output, &proof.capsule)?;
                write_star_previous(output, proof.previous)?;
                if let Some(subject) = &proof.destination.observed_subject {
                    output.write_all(&[1])?;
                    write_bytes(output, subject.as_bytes())
                } else {
                    output.write_all(&[0])
                }
            }
        }
    }
}

pub(crate) struct ReadReceiptCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) proof: OutQuote,
}

impl ReadReceiptCommand {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.proof.valid()
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut budget = 96 + 156 + MAX_TEXT;
        let command = Self {
            sequence: u64::from_be_bytes(array(input)?),
            peer: array(input)?,
            route: bytes(input, 29, 96, &mut budget)?,
            proof: OutQuote {
                identity: array(input)?,
                capsule: bytes(input, 29, 156, &mut budget)?,
                body: String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                    .map_err(|_| invalid())?,
            },
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        write_bytes(output, &self.route)?;
        output.write_all(&self.proof.identity)?;
        write_bytes(output, &self.proof.capsule)?;
        write_bytes(output, self.proof.body.as_bytes())
    }
}

/// Body-free authority for the exact from-me direct message index.
pub(crate) struct OwnPrivateRemoval {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) capsule: Vec<u8>,
}

impl OwnPrivateRemoval {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && self.key != [0; 32]
            && (29..=96).contains(&self.route.len())
            && (29..=156).contains(&self.capsule.len())
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut budget = 96 + 156;
        let command = Self {
            sequence: u64::from_be_bytes(array(input)?),
            peer: array(input)?,
            key: array(input)?,
            route: bytes(input, 29, 96, &mut budget)?,
            capsule: bytes(input, 29, 156, &mut budget)?,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        output.write_all(&self.key)?;
        write_bytes(output, &self.route)?;
        write_bytes(output, &self.capsule)
    }
}

pub(crate) struct GroupMessageTarget {
    pub(crate) actor: Scope,
    pub(crate) destination: GroupDestination,
}

#[derive(Clone, Copy)]
pub(crate) enum PinAction {
    Hours24,
    Days7,
    Days30,
    Unpin,
}

#[derive(Clone, Copy)]
pub(crate) enum MessageAction {
    Reaction(u8),
    Pin(PinAction),
}

impl MessageAction {
    fn read(tag: u8) -> io::Result<Self> {
        use PinAction as Pin;
        match tag {
            0..=7 => Ok(Self::Reaction(tag)),
            8 => Ok(Self::Pin(Pin::Hours24)),
            9 => Ok(Self::Pin(Pin::Days7)),
            10 => Ok(Self::Pin(Pin::Days30)),
            11 => Ok(Self::Pin(Pin::Unpin)),
            _ => Err(invalid()),
        }
    }

    pub(crate) const fn tag(self) -> u8 {
        match self {
            Self::Reaction(glyph) => glyph,
            Self::Pin(PinAction::Hours24) => 8,
            Self::Pin(PinAction::Days7) => 9,
            Self::Pin(PinAction::Days30) => 10,
            Self::Pin(PinAction::Unpin) => 11,
        }
    }

    fn valid(self) -> bool {
        !matches!(self,Self::Reaction(glyph) if glyph>7)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct DirectReactionRemoval {
    pub(crate) actor: Scope,
    pub(crate) authored_ms: i64,
    pub(crate) server_ms: i64,
    pub(crate) glyph: u8,
}

impl DirectReactionRemoval {
    pub(crate) fn valid(self) -> bool {
        self.actor != [0; 32]
            && self.authored_ms > 0
            && self.server_ms > 0
            && self.authored_ms <= self.server_ms.saturating_add(600_000)
            && (1..=7).contains(&self.glyph)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let revision = Self {
            actor: array(input)?,
            authored_ms: i64::from_be_bytes(array(input)?),
            server_ms: i64::from_be_bytes(array(input)?),
            glyph: array::<1>(input)?[0],
        };
        revision.valid().then_some(revision).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.actor)?;
        output.write_all(&self.authored_ms.to_be_bytes())?;
        output.write_all(&self.server_ms.to_be_bytes())?;
        output.write_all(&[self.glyph])
    }
}

pub(crate) enum MessageActionProof {
    Received(OutQuote),
    OwnDirectPin { key: Scope, capsule: Vec<u8> },
}

pub(crate) struct MessageActionCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) proof: MessageActionProof,
    pub(crate) action: MessageAction,
    pub(crate) group: Option<GroupMessageTarget>,
    pub(crate) direct_removal: Option<DirectReactionRemoval>,
}

impl MessageActionCommand {
    pub(crate) fn own_pin(&self) -> bool {
        matches!(&self.proof, MessageActionProof::OwnDirectPin { .. })
    }

    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && match &self.proof {
                MessageActionProof::Received(proof) => proof.valid(),
                MessageActionProof::OwnDirectPin { key, capsule } => {
                    *key != [0; 32]
                        && (29..=156).contains(&capsule.len())
                        && self.group.is_none()
                        && self.direct_removal.is_none()
                        && matches!(self.action, MessageAction::Pin(_))
                }
            }
            && self.action.valid()
            && (self.direct_removal.is_some()
                == (self.group.is_none() && matches!(self.action, MessageAction::Reaction(0))))
            && self.direct_removal.is_none_or(DirectReactionRemoval::valid)
            && self
                .group
                .as_ref()
                .is_none_or(|group| group.actor != [0; 32] && group.destination.valid())
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let action = MessageAction::read(array::<1>(input)?[0])?;
        let mut budget = 96 + 156 + MAX_TEXT + 120;
        let kind = array::<1>(input)?[0];
        let group = match kind {
            0 | 3 => None,
            1 | 2 => {
                let actor = array(input)?;
                let observed_subject = if kind == 2 {
                    Some(
                        String::from_utf8(bytes(input, 1, 120, &mut budget)?)
                            .map_err(|_| invalid())?,
                    )
                } else {
                    None
                };
                Some(GroupMessageTarget {
                    actor,
                    destination: GroupDestination { observed_subject },
                })
            }
            _ => return Err(invalid()),
        };
        if kind == 3 && !matches!(action, MessageAction::Pin(_)) {
            return Err(invalid());
        }
        let direct_removal = if kind == 0 && matches!(action, MessageAction::Reaction(0)) {
            Some(DirectReactionRemoval::read(input)?)
        } else {
            None
        };
        let route = bytes(input, 29, 96, &mut budget)?;
        let key = array(input)?;
        let capsule = bytes(input, 29, 156, &mut budget)?;
        let proof = if kind == 3 {
            MessageActionProof::OwnDirectPin { key, capsule }
        } else {
            MessageActionProof::Received(OutQuote {
                identity: key,
                capsule,
                body: String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                    .map_err(|_| invalid())?,
            })
        };
        let command = Self {
            sequence,
            peer,
            route,
            proof,
            action,
            group,
            direct_removal,
        };
        if !command.valid() {
            return Err(invalid());
        }
        Ok(command)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        output.write_all(&[self.action.tag()])?;
        match &self.group {
            None => output.write_all(&[if self.own_pin() { 3 } else { 0 }])?,
            Some(group) => {
                output.write_all(&[if group.destination.observed_subject.is_some() {
                    2
                } else {
                    1
                }])?;
                output.write_all(&group.actor)?;
                if let Some(subject) = &group.destination.observed_subject {
                    write_bytes(output, subject.as_bytes())?;
                }
            }
        }
        if let Some(reviewed) = self.direct_removal {
            reviewed.write(output)?;
        }
        write_bytes(output, &self.route)?;
        match &self.proof {
            MessageActionProof::Received(proof) => {
                output.write_all(&proof.identity)?;
                write_bytes(output, &proof.capsule)?;
                write_bytes(output, proof.body.as_bytes())
            }
            MessageActionProof::OwnDirectPin { key, capsule } => {
                output.write_all(key)?;
                write_bytes(output, capsule)
            }
        }
    }
}

pub(crate) struct OwnCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) capsule: Vec<u8>,
    pub(crate) created_ms: i64,
    pub(crate) group: Option<GroupDestination>,
    pub(crate) action: MutationAction,
}

impl OwnCommand {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && self.key != [0; 32]
            && self.created_ms > 0
            && (29..=96).contains(&self.route.len())
            && (29..=156).contains(&self.capsule.len())
            && self
                .group
                .as_ref()
                .is_none_or(|group| group.valid() && matches!(&self.action, MutationAction::Revoke))
            && match &self.action {
                MutationAction::Edit(body) => valid_text(body),
                MutationAction::Revoke => true,
                MutationAction::RemovedForMe => false,
            }
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let mut budget = 96 + 156 + 120 + MAX_TEXT;
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let key = array(input)?;
        let created_ms = i64::from_be_bytes(array(input)?);
        let route = bytes(input, 29, 96, &mut budget)?;
        let capsule = bytes(input, 29, 156, &mut budget)?;
        let group = match array::<1>(input)?[0] {
            0 => None,
            1 => Some(GroupDestination {
                observed_subject: None,
            }),
            2 => Some(GroupDestination {
                observed_subject: Some(
                    String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?,
                ),
            }),
            _ => return Err(invalid()),
        };
        let action = match array::<1>(input)?[0] {
            1 => MutationAction::Edit(
                String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                    .map_err(|_| invalid())?,
            ),
            2 => MutationAction::Revoke,
            _ => return Err(invalid()),
        };
        let command = Self {
            sequence,
            peer,
            key,
            route,
            capsule,
            created_ms,
            group,
            action,
        };
        if !command.valid() {
            return Err(invalid());
        }
        Ok(command)
    }

    fn write(&self, out: &mut impl Write) -> io::Result<()> {
        out.write_all(&self.sequence.to_be_bytes())?;
        out.write_all(&self.peer)?;
        out.write_all(&self.key)?;
        out.write_all(&self.created_ms.to_be_bytes())?;
        write_bytes(out, &self.route)?;
        write_bytes(out, &self.capsule)?;
        match &self.group {
            None => out.write_all(&[0])?,
            Some(group) => {
                if let Some(subject) = &group.observed_subject {
                    out.write_all(&[2])?;
                    write_bytes(out, subject.as_bytes())?;
                } else {
                    out.write_all(&[1])?;
                }
            }
        }
        match &self.action {
            MutationAction::Edit(text) => {
                out.write_all(&[1])?;
                write_bytes(out, text.as_bytes())
            }
            MutationAction::Revoke => out.write_all(&[2]),
            MutationAction::RemovedForMe => Err(invalid()),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum UnlinkOutcome {
    NotStarted = 1,
    Confirmed = 2,
    Unknown = 3,
    ConfirmedNotRecorded = 4,
}

impl UnlinkOutcome {
    fn read(tag: u8) -> io::Result<Self> {
        match tag {
            1 => Ok(Self::NotStarted),
            2 => Ok(Self::Confirmed),
            3 => Ok(Self::Unknown),
            4 => Ok(Self::ConfirmedNotRecorded),
            _ => Err(invalid()),
        }
    }
}

pub(crate) const MAX_GROUP_RECEIPT_PARTICIPANTS: u16 = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupReceiptQuery {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) key: Scope,
}

impl GroupReceiptQuery {
    fn valid(self) -> bool {
        self.sequence != 0 && self.peer != [0; 32] && self.key != [0; 32]
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let request = Self {
            sequence: u64::from_be_bytes(array(input)?),
            peer: array(input)?,
            key: array(input)?,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }

    fn write(self, output: &mut impl Write) -> io::Result<()> {
        if !self.valid() {
            return Err(invalid());
        }
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        output.write_all(&self.key)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct GroupReceiptCounts {
    pub(crate) delivered: u16,
    pub(crate) read: u16,
}

impl GroupReceiptCounts {
    fn read(input: &mut impl Read) -> io::Result<Option<Self>> {
        match array::<1>(input)?[0] {
            0 => Ok(None),
            1 => {
                let value = Self {
                    delivered: u16::from_be_bytes(array(input)?),
                    read: u16::from_be_bytes(array(input)?),
                };
                (value.delivered <= MAX_GROUP_RECEIPT_PARTICIPANTS
                    && value.read <= MAX_GROUP_RECEIPT_PARTICIPANTS)
                    .then_some(Some(value))
                    .ok_or_else(invalid)
            }
            _ => Err(invalid()),
        }
    }

    fn write(value: Option<Self>, output: &mut impl Write) -> io::Result<()> {
        let Some(value) = value else {
            return output.write_all(&[0]);
        };
        if value.delivered > MAX_GROUP_RECEIPT_PARTICIPANTS
            || value.read > MAX_GROUP_RECEIPT_PARTICIPANTS
        {
            return Err(invalid());
        }
        output.write_all(&[1])?;
        output.write_all(&value.delivered.to_be_bytes())?;
        output.write_all(&value.read.to_be_bytes())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum ContactBlockAction {
    Block = 1,
    Unblock = 2,
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum ContactBlockOutcome {
    NotStarted = 1,
    Acknowledged = 2,
    Unknown = 3,
}

pub(crate) struct ContactBlockCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) ending: [u8; 4],
    pub(crate) action: ContactBlockAction,
}

impl ContactBlockCommand {
    fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.ending.iter().all(u8::is_ascii_digit)
    }
    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let ending = array(input)?;
        let action = match array::<1>(input)?[0] {
            1 => ContactBlockAction::Block,
            2 => ContactBlockAction::Unblock,
            _ => return Err(invalid()),
        };
        let mut budget = 96;
        let route = bytes(input, 29, 96, &mut budget)?;
        let command = Self {
            sequence,
            peer,
            route,
            ending,
            action,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }
    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        output.write_all(&self.ending)?;
        output.write_all(&[self.action as u8])?;
        write_bytes(output, &self.route)
    }
}

pub(crate) const MAX_ABOUT_TEXT: usize = 160;

pub(crate) fn valid_about(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= MAX_ABOUT_TEXT
        && text.trim() == text
        && !text.chars().any(|c| {
            c.is_control()
                || matches!(c,
            '\u{061c}'|'\u{200e}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2066}'..='\u{2069}')
        })
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum AboutKind {
    Set = 1,
    Clear = 2,
}

impl AboutKind {
    fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => Ok(Self::Set),
            2 => Ok(Self::Clear),
            _ => Err(invalid()),
        }
    }
}

pub(crate) enum AboutAction {
    Set(String),
    Clear,
}

impl AboutAction {
    pub(crate) fn kind(&self) -> AboutKind {
        match self {
            Self::Set(_) => AboutKind::Set,
            Self::Clear => AboutKind::Clear,
        }
    }
}

#[derive(Clone, Copy)]
#[repr(u8)]
pub(crate) enum AboutOutcome {
    NotStarted = 1,
    Acknowledged = 2,
    Unknown = 3,
}

pub(crate) struct AboutCommand {
    pub(crate) sequence: u64,
    pub(crate) scope: Scope,
    pub(crate) action: AboutAction,
}
impl AboutCommand {
    pub(crate) fn valid(&self) -> bool {
        self.sequence != 0
            && self.scope != [0; 32]
            && match &self.action {
                AboutAction::Set(text) => valid_about(text),
                AboutAction::Clear => true,
            }
    }
    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let scope = array(input)?;
        let action = match AboutKind::read(input)? {
            AboutKind::Set => {
                let mut budget = MAX_ABOUT_TEXT;
                AboutAction::Set(
                    String::from_utf8(bytes(input, 1, MAX_ABOUT_TEXT, &mut budget)?)
                        .map_err(|_| invalid())?,
                )
            }
            AboutKind::Clear => AboutAction::Clear,
        };
        let request = Self {
            sequence,
            scope,
            action,
        };
        request.valid().then_some(request).ok_or_else(invalid)
    }
    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.scope)?;
        output.write_all(&[self.action.kind() as u8])?;
        if let AboutAction::Set(text) = &self.action {
            write_bytes(output, text.as_bytes())?;
        }
        Ok(())
    }
}

pub(crate) struct PollPublishCommand {
    pub(crate) sequence: u64,
    pub(crate) peer: Scope,
    pub(crate) route: Vec<u8>,
    pub(crate) poll: Poll,
}
impl PollPublishCommand {
    pub(crate) fn valid(&self) -> bool {
        self.sequence != 0
            && self.peer != [0; 32]
            && (29..=96).contains(&self.route.len())
            && self.poll.valid()
    }
    fn read(input: &mut impl Read) -> io::Result<Self> {
        let sequence = u64::from_be_bytes(array(input)?);
        let peer = array(input)?;
        let mut budget = 96 + 16 + POLL_QUESTION + POLL_OPTIONS * (POLL_OPTION + 4);
        let route = bytes(input, 29, 96, &mut budget)?;
        let poll = Poll::read(input, &mut budget)?.ok_or_else(invalid)?;
        let command = Self {
            sequence,
            peer,
            route,
            poll,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }
    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.sequence.to_be_bytes())?;
        output.write_all(&self.peer)?;
        write_bytes(output, &self.route)?;
        Poll::write(Some(&self.poll), output)
    }
}

fn valid_group_subject(s: &str) -> bool {
    (1..=120).contains(&s.len()) && s.trim() == s && !s.chars().any(|ch| {
        ch.is_control() || matches!(ch,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    })
}

pub(crate) struct GroupPollCommand {
    pub(crate) publish: PollPublishCommand,
    pub(crate) account: Scope,
    pub(crate) until_ns: u64,
    pub(crate) subject: Option<String>,
}
impl GroupPollCommand {
    pub(crate) fn valid(&self) -> bool {
        self.publish.valid()
            && self.account != [0; 32]
            && self.until_ns != 0
            && self.subject.as_deref().is_none_or(valid_group_subject)
    }

    fn read(input: &mut impl Read) -> io::Result<Self> {
        let account = array(input)?;
        let until_ns = u64::from_be_bytes(array(input)?);
        let mut budget = 120;
        let subject = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                Some(String::from_utf8(bytes(input, 1, 120, &mut budget)?).map_err(|_| invalid())?)
            }
            _ => return Err(invalid()),
        };
        let command = Self {
            account,
            until_ns,
            subject,
            publish: PollPublishCommand::read(input)?,
        };
        command.valid().then_some(command).ok_or_else(invalid)
    }

    fn write(&self, output: &mut impl Write) -> io::Result<()> {
        output.write_all(&self.account)?;
        output.write_all(&self.until_ns.to_be_bytes())?;
        output.write_all(&[u8::from(self.subject.is_some())])?;
        if let Some(subject) = self.subject.as_deref() {
            write_bytes(output, subject.as_bytes())?;
        }
        self.publish.write(output)
    }
}

pub(crate) enum Control {
    LookupPhone(PhoneQuery),
    Unlink {
        scope: Scope,
        ticket: Scope,
    },
    Committed {
        batch: u64,
        stored: bool,
        new_media: Vec<MediaKey>,
        new_vote_polls: Vec<MediaKey>,
    },
    Send(SendText),
    SetChat(SetChat),
    SetMessageStar(StarCommand),
    ApplyMessageAction(MessageActionCommand),
    SendReadReceipt(ReadReceiptCommand),
    RemoveDirectForMe(ReadReceiptCommand),
    RemoveOwnDirectForMe(OwnPrivateRemoval),
    MutateOwnMessage(OwnCommand),
    ReadGroupInfo(GroupInfoRequest),
    ReadGroupInvite(GroupInviteRequest),
    ReadGroupJoinRequests(GroupJoinRequestsQuery),
    ReadGroupReceipts(GroupReceiptQuery),
    ChangeContactBlock(ContactBlockCommand),
    ReadBlockedContacts(BlockedContactsQuery),
    ReadDeviceInventory(DeviceInventoryQuery),
    ReadContactAbout(ContactAboutRequest),
    ChangeOwnAbout(AboutCommand),
    OwnDisplayName(DisplayNameRequest),
    MatchReactionActors(ReactionActorRequest),
    ReadOwnReadPrivacy(ReadPrivacyQuery),
    ChangeOwnReadPrivacy(ReadPrivacyChange),
    SendDirectPoll(PollPublishCommand),
    SendGroupPoll(GroupPollCommand),
    SendContentShare(ContentShareCommand),
    VotePoll(PollVoteCommand),
    ReadContactCard(ContactCardQuery),
    ChangeGroupProperty(GroupPropertyRequest),
    LeaveGroup(GroupLeaveRequest),
    CreateGroup(CreateGroupRequest),
    ChangeGroupMember(GroupMemberRequest),
    Dispatch {
        attempt: Attempt,
        key: Scope,
    },
    Discard {
        attempt: Attempt,
    },
    SavedContacts {
        batch: u64,
        stored: bool,
    },
    SavedGroups {
        batch: u64,
        stored: bool,
    },
    SavedStars {
        batch: u64,
        stored: bool,
        committed_own: u64,
    },
    SavedInboxObservation {
        batch: u64,
        stored: bool,
    },
    ReviewMedia {
        request: u64,
        media: MediaLookup,
        purpose: MediaPurpose,
        group_author: Option<Scope>,
    },
    AuthorizeGroupVoice {
        request: u64,
    },
    RetireGroupVoice {
        request: u64,
    },
    FetchMedia {
        request: u64,
    },
}

impl Control {
    #[deny(unreachable_patterns, reason = "duplicate control tags break decoding")]
    pub(crate) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => {
                let batch = u64::from_be_bytes(array(input)?);
                let stored = array::<1>(input)?[0];
                let count = usize::from(u16::from_be_bytes(array(input)?));
                if batch == 0 || stored > 1 || count > MAX_BATCH || (stored == 0 && count != 0) {
                    return Err(invalid());
                }
                let mut new_media = Vec::with_capacity(count);
                for _ in 0..count {
                    let key = (array(input)?, array(input)?);
                    if !valid_media_key(&key) {
                        return Err(invalid());
                    }
                    new_media.push(key);
                }
                let polls = usize::from(u16::from_be_bytes(array(input)?));
                if polls > MAX_BATCH - count || (stored == 0 && polls != 0) {
                    return Err(invalid());
                }
                let mut new_vote_polls = Vec::with_capacity(polls);
                for _ in 0..polls {
                    let key = (array(input)?, array(input)?);
                    if !valid_media_key(&key) {
                        return Err(invalid());
                    }
                    new_vote_polls.push(key);
                }
                Ok(Self::Committed {
                    batch,
                    stored: stored == 1,
                    new_media,
                    new_vote_polls,
                })
            }
            2 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let attempt = array(input)?;
                let peer = array(input)?;
                if sequence == 0 || attempt == [0; 16] || peer == [0; 32] {
                    return Err(invalid());
                }
                let mut budget = MAX_TEXT * 2 + 96 + 156 + 120;
                let route = bytes(input, 29, 96, &mut budget)?;
                let group = match array::<1>(input)?[0] {
                    0 => None,
                    1 => Some(GroupDestination {
                        observed_subject: None,
                    }),
                    2 => {
                        let subject = String::from_utf8(bytes(input, 1, 120, &mut budget)?)
                            .map_err(|_| invalid())?;
                        let group = GroupDestination {
                            observed_subject: Some(subject),
                        };
                        if !group.valid() {
                            return Err(invalid());
                        }
                        Some(group)
                    }
                    _ => return Err(invalid()),
                };
                let body = String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                    .map_err(|_| invalid())?;
                if !valid_text(&body) {
                    return Err(invalid());
                }
                let quote = match array::<1>(input)?[0] {
                    0 => None,
                    1 => {
                        let identity = array(input)?;
                        let capsule = bytes(input, 29, 156, &mut budget)?;
                        let body = String::from_utf8(bytes(input, 1, MAX_TEXT, &mut budget)?)
                            .map_err(|_| invalid())?;
                        let quoted = OutQuote {
                            identity,
                            capsule,
                            body,
                        };
                        if !quoted.valid() {
                            return Err(invalid());
                        }
                        Some(quoted)
                    }
                    _ => return Err(invalid()),
                };
                let group_quote_actor = if group.is_some() && quote.is_some() {
                    let actor: Scope = array(input)?;
                    if actor == [0; 32] {
                        return Err(invalid());
                    }
                    Some(actor)
                } else {
                    None
                };
                Ok(Self::Send(SendText {
                    sequence,
                    attempt,
                    peer,
                    route,
                    body,
                    quote,
                    group_quote_actor,
                    group,
                }))
            }
            3 => {
                let batch = u64::from_be_bytes(array(input)?);
                let stored = array::<1>(input)?[0];
                if batch == 0 || stored > 1 {
                    return Err(invalid());
                }
                Ok(Self::SavedContacts {
                    batch,
                    stored: stored == 1,
                })
            }
            4 => {
                let batch = u64::from_be_bytes(array(input)?);
                let ok = array::<1>(input)?[0];
                if batch == 0 || ok > 1 {
                    return Err(invalid());
                }
                Ok(Self::SavedGroups {
                    batch,
                    stored: ok == 1,
                })
            }
            5 => {
                let attempt = array(input)?;
                let key = array(input)?;
                if attempt == [0; 16] || key == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::Dispatch { attempt, key })
            }
            6 => {
                let attempt = array(input)?;
                if attempt == [0; 16] {
                    return Err(invalid());
                }
                Ok(Self::Discard { attempt })
            }
            7 => {
                let request = u64::from_be_bytes(array(input)?);
                let media = MediaLookup {
                    key: (array(input)?, array(input)?),
                    kind: MediaKind::read(array::<1>(input)?[0])?,
                    bytes: u64::from_be_bytes(array(input)?),
                };
                let purpose = MediaPurpose::read(array::<1>(input)?[0])?;
                if request == 0 || !purpose.allows(media) {
                    return Err(invalid());
                }
                let group_author = if purpose == MediaPurpose::PlayVoice {
                    let author: Scope = array(input)?;
                    (author != [0; 32]).then_some(author)
                } else {
                    None
                };
                Ok(Self::ReviewMedia {
                    request,
                    media,
                    purpose,
                    group_author,
                })
            }
            8 => {
                let request = u64::from_be_bytes(array(input)?);
                if request == 0 {
                    return Err(invalid());
                }
                Ok(Self::FetchMedia { request })
            }
            9 => {
                let batch = u64::from_be_bytes(array(input)?);
                let stored = array::<1>(input)?[0];
                if batch == 0 || stored > 1 {
                    return Err(invalid());
                }
                let committed_own = u64::from_be_bytes(array(input)?);
                if stored == 0 && committed_own != 0 {
                    return Err(invalid());
                }
                Ok(Self::SavedStars {
                    batch,
                    stored: stored == 1,
                    committed_own,
                })
            }
            10 => {
                let batch = u64::from_be_bytes(array(input)?);
                let stored = array::<1>(input)?[0];
                if batch == 0 || stored > 1 {
                    return Err(invalid());
                }
                Ok(Self::SavedInboxObservation {
                    batch,
                    stored: stored == 1,
                })
            }
            11 => Ok(Self::SetChat(SetChat::read(input)?)),
            12 => Ok(Self::SetMessageStar(StarCommand::read(input)?)),
            13 => Ok(Self::ApplyMessageAction(MessageActionCommand::read(input)?)),
            14 => Ok(Self::MutateOwnMessage(OwnCommand::read(input)?)),
            15 => Ok(Self::ReadGroupInfo(GroupInfoRequest::read(input)?)),
            17 => Ok(Self::SendReadReceipt(ReadReceiptCommand::read(input)?)),
            19 => Ok(Self::LookupPhone(PhoneQuery::read(input)?)),
            20 => Ok(Self::LeaveGroup(GroupLeaveRequest::read(input)?)),
            21 => Ok(Self::CreateGroup(CreateGroupRequest::read(input)?)),
            22 => Ok(Self::ChangeGroupMember(GroupMemberRequest::read(input)?)),
            23 => Ok(Self::ReadGroupReceipts(GroupReceiptQuery::read(input)?)),
            24 => Ok(Self::ChangeContactBlock(ContactBlockCommand::read(input)?)),
            25 => Ok(Self::ChangeOwnAbout(AboutCommand::read(input)?)),
            26 => Ok(Self::SendDirectPoll(PollPublishCommand::read(input)?)),
            40 => Ok(Self::SendGroupPoll(GroupPollCommand::read(input)?)),
            27 => Ok(Self::ReadGroupInvite(GroupInviteRequest::read(input)?)),
            28 => Ok(Self::VotePoll(PollVoteCommand::read(input)?)),
            29 => Ok(Self::ReadContactCard(ContactCardQuery::read(input)?)),
            30 => Ok(Self::RemoveDirectForMe(ReadReceiptCommand::read(input)?)),
            41 => Ok(Self::RemoveOwnDirectForMe(OwnPrivateRemoval::read(input)?)),
            31 => Ok(Self::ReadGroupJoinRequests(GroupJoinRequestsQuery::read(
                input,
            )?)),
            32 => Ok(Self::ReadOwnReadPrivacy(ReadPrivacyQuery::read(input)?)),
            33 => Ok(Self::ChangeOwnReadPrivacy(ReadPrivacyChange::read(input)?)),
            34 => Ok(Self::ReadBlockedContacts(BlockedContactsQuery::read(
                input,
            )?)),
            43 => Ok(Self::ReadContactAbout(ContactAboutRequest::read(input)?)),
            42 => Ok(Self::ReadDeviceInventory(DeviceInventoryQuery::read(
                input,
            )?)),
            35 => Ok(Self::OwnDisplayName(DisplayNameRequest::read(input)?)),
            36 => Ok(Self::MatchReactionActors(ReactionActorRequest::read(
                input,
            )?)),
            37 => Ok(Self::SendContentShare(ContentShareCommand::read(input)?)),
            tag @ (38 | 39) => {
                let request = u64::from_be_bytes(array(input)?);
                if request == 0 {
                    return Err(invalid());
                }
                if tag == 38 {
                    Ok(Self::AuthorizeGroupVoice { request })
                } else {
                    Ok(Self::RetireGroupVoice { request })
                }
            }
            18 => {
                let scope = array(input)?;
                let ticket = array(input)?;
                if scope == [0; 32] || ticket == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::Unlink { scope, ticket })
            }
            16 => Ok(Self::ChangeGroupProperty(GroupPropertyRequest::read(
                input,
            )?)),
            _ => Err(invalid()),
        }
    }

    pub(crate) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Committed {
                batch,
                stored,
                new_media,
                new_vote_polls,
            } if *batch != 0
                && new_media.len().saturating_add(new_vote_polls.len()) <= MAX_BATCH
                && (*stored || (new_media.is_empty() && new_vote_polls.is_empty()))
                && new_media.iter().chain(new_vote_polls).all(valid_media_key) =>
            {
                output.write_all(&[1])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[u8::from(*stored)])?;
                output.write_all(&(new_media.len() as u16).to_be_bytes())?;
                for (peer, event) in new_media {
                    output.write_all(peer)?;
                    output.write_all(event)?;
                }
                output.write_all(&(new_vote_polls.len() as u16).to_be_bytes())?;
                for (peer, event) in new_vote_polls {
                    output.write_all(peer)?;
                    output.write_all(event)?;
                }
            }
            Self::ReviewMedia {
                request,
                media,
                purpose,
                group_author,
            } if *request != 0
                && purpose.allows(*media)
                && group_author.is_none_or(|actor| {
                    *purpose == MediaPurpose::PlayVoice && actor != [0; 32]
                }) =>
            {
                output.write_all(&[7])?;
                output.write_all(&request.to_be_bytes())?;
                output.write_all(&media.key.0)?;
                output.write_all(&media.key.1)?;
                output.write_all(&[media.kind as u8])?;
                output.write_all(&media.bytes.to_be_bytes())?;
                output.write_all(&[*purpose as u8])?;
                if *purpose == MediaPurpose::PlayVoice {
                    output.write_all(&group_author.unwrap_or([0; 32]))?;
                }
            }
            Self::AuthorizeGroupVoice { request } if *request != 0 => {
                output.write_all(&[38])?;
                output.write_all(&request.to_be_bytes())?;
            }
            Self::RetireGroupVoice { request } if *request != 0 => {
                output.write_all(&[39])?;
                output.write_all(&request.to_be_bytes())?;
            }
            Self::FetchMedia { request } if *request != 0 => {
                output.write_all(&[8])?;
                output.write_all(&request.to_be_bytes())?;
            }
            Self::Dispatch { attempt, key } if *attempt != [0; 16] && *key != [0; 32] => {
                output.write_all(&[5])?;
                output.write_all(attempt)?;
                output.write_all(key)?;
            }
            Self::Discard { attempt } if *attempt != [0; 16] => {
                output.write_all(&[6])?;
                output.write_all(attempt)?;
            }
            Self::SavedGroups { batch, stored } if *batch != 0 => {
                output.write_all(&[4])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[u8::from(*stored)])?;
            }
            Self::LookupPhone(query) if query.valid() => {
                output.write_all(&[19])?;
                query.write(output)?;
            }
            Self::Unlink { scope, ticket } if *scope != [0; 32] && *ticket != [0; 32] => {
                output.write_all(&[18])?;
                output.write_all(scope)?;
                output.write_all(ticket)?;
            }
            Self::RemoveDirectForMe(request) if request.valid() => {
                output.write_all(&[30])?;
                request.write(output)?;
            }
            Self::RemoveOwnDirectForMe(request) if request.valid() => {
                output.write_all(&[41])?;
                request.write(output)?;
            }
            Self::SendReadReceipt(request) if request.valid() => {
                output.write_all(&[17])?;
                request.write(output)?;
            }
            Self::ChangeGroupMember(request) if request.valid() => {
                output.write_all(&[22])?;
                request.write(output)?;
            }
            Self::CreateGroup(request) if request.valid() => {
                output.write_all(&[21])?;
                request.write(output)?;
            }
            Self::LeaveGroup(request) if request.valid() => {
                output.write_all(&[20])?;
                request.write(output)?;
            }
            Self::ChangeGroupProperty(request) if request.valid() => {
                output.write_all(&[16])?;
                request.write(output)?;
            }
            Self::ReadContactCard(query) if query.valid() => {
                output.write_all(&[29])?;
                query.write(output)?;
            }
            Self::VotePoll(command) if command.valid() => {
                output.write_all(&[28])?;
                command.write(output)?;
            }
            Self::SendDirectPoll(command) if command.valid() => {
                output.write_all(&[26])?;
                command.write(output)?;
            }
            Self::SendGroupPoll(command) if command.valid() => {
                output.write_all(&[40])?;
                command.write(output)?;
            }
            Self::ChangeOwnReadPrivacy(command) if command.valid() => {
                output.write_all(&[33])?;
                command.write(output)?;
            }
            Self::ReadOwnReadPrivacy(query) if query.valid() => {
                output.write_all(&[32])?;
                query.write(output)?;
            }
            Self::ChangeOwnAbout(command) if command.valid() => {
                output.write_all(&[25])?;
                command.write(output)?;
            }
            Self::ReadBlockedContacts(query) if query.valid() => {
                output.write_all(&[34])?;
                query.write(output)?;
            }
            Self::ReadContactAbout(request) => {
                output.write_all(&[43])?;
                request.write(output)?;
            }
            Self::ReadDeviceInventory(query) if query.valid() => {
                output.write_all(&[42])?;
                query.write(output)?;
            }
            Self::OwnDisplayName(request) if request.valid() => {
                output.write_all(&[35])?;
                request.write(output)?;
            }
            Self::MatchReactionActors(request) if request.valid() => {
                output.write_all(&[36])?;
                request.write(output)?;
            }
            Self::SendContentShare(command) if command.valid() => {
                output.write_all(&[37])?;
                command.write(output)?;
            }
            Self::ChangeContactBlock(command) if command.valid() => {
                output.write_all(&[24])?;
                command.write(output)?;
            }
            Self::ReadGroupReceipts(request) => {
                output.write_all(&[23])?;
                request.write(output)?;
            }
            Self::ReadGroupInvite(request) if request.valid() => {
                output.write_all(&[27])?;
                request.write(output)?;
            }
            Self::ReadGroupJoinRequests(query) if query.valid() => {
                output.write_all(&[31])?;
                query.write(output)?;
            }
            Self::ReadGroupInfo(request) if request.valid() => {
                output.write_all(&[15])?;
                request.write(output)?;
            }
            Self::MutateOwnMessage(command) if command.valid() => {
                output.write_all(&[14])?;
                command.write(output)?;
            }
            Self::ApplyMessageAction(command) if command.valid() => {
                output.write_all(&[13])?;
                command.write(output)?;
            }
            Self::SetMessageStar(command) if command.valid() => {
                output.write_all(&[12])?;
                command.write(output)?;
            }
            Self::SetChat(command) if command.valid() => {
                output.write_all(&[11])?;
                command.write(output)?;
            }
            Self::SavedInboxObservation { batch, stored } if *batch != 0 => {
                output.write_all(&[10])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[u8::from(*stored)])?;
            }
            Self::SavedStars {
                batch,
                stored,
                committed_own,
            } if *batch != 0 && (*stored || *committed_own == 0) => {
                output.write_all(&[9])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[u8::from(*stored)])?;
                output.write_all(&committed_own.to_be_bytes())?;
            }
            Self::SavedContacts { batch, stored } if *batch != 0 => {
                output.write_all(&[3])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[u8::from(*stored)])?;
            }
            Self::Send(send)
                if send.sequence != 0
                    && send.attempt != [0; 16]
                    && send.peer != [0; 32]
                    && (29..=96).contains(&send.route.len())
                    && valid_text(&send.body)
                    && send.quote.as_ref().is_none_or(OutQuote::valid)
                    && send.group_quote_actor != Some([0; 32])
                    && send.group_quote_actor.is_some()
                        == (send.group.is_some() && send.quote.is_some())
                    && send.group.as_ref().is_none_or(GroupDestination::valid) =>
            {
                output.write_all(&[2])?;
                output.write_all(&send.sequence.to_be_bytes())?;
                output.write_all(&send.attempt)?;
                output.write_all(&send.peer)?;
                write_bytes(output, &send.route)?;
                match &send.group {
                    None => output.write_all(&[0])?,
                    Some(GroupDestination {
                        observed_subject: None,
                    }) => output.write_all(&[1])?,
                    Some(GroupDestination {
                        observed_subject: Some(subject),
                    }) => {
                        output.write_all(&[2])?;
                        write_bytes(output, subject.as_bytes())?;
                    }
                }
                write_bytes(output, send.body.as_bytes())?;
                if let Some(quote) = &send.quote {
                    output.write_all(&[1])?;
                    output.write_all(&quote.identity)?;
                    write_bytes(output, &quote.capsule)?;
                    write_bytes(output, quote.body.as_bytes())?;
                    if let Some(actor) = send.group_quote_actor {
                        output.write_all(&actor)?;
                    }
                } else {
                    output.write_all(&[0])?;
                }
            }
            _ => return Err(invalid()),
        }
        output.flush()
    }
}

fn array<const N: usize>(input: &mut impl Read) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    input.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn bytes(input: &mut impl Read, min: usize, max: usize, budget: &mut usize) -> io::Result<Vec<u8>> {
    let len = usize::from(u16::from_be_bytes(array(input)?));
    if !(min..=max).contains(&len) || len > *budget {
        return Err(invalid());
    }
    *budget -= len;
    let mut out = vec![0; len];
    input.read_exact(&mut out)?;
    Ok(out)
}

fn write_bytes(output: &mut impl Write, value: &[u8]) -> io::Result<()> {
    output.write_all(
        &u16::try_from(value.len())
            .map_err(|_| invalid())?
            .to_be_bytes(),
    )?;
    output.write_all(value)
}

pub(crate) fn valid_text(text: &str) -> bool {
    !text.trim().is_empty() && text.len() <= MAX_TEXT && !text.contains('\0')
}

fn read_batch(input: &mut impl Read) -> io::Result<Frame> {
    let batch = u64::from_be_bytes(array(input)?);
    let count = usize::from(u16::from_be_bytes(array(input)?));
    if batch == 0 || count > MAX_BATCH {
        return Err(invalid());
    }
    let mut rows = Vec::with_capacity(count);
    let mut budget = MAX_BYTES - count * TEXT_CHARGE;
    for _ in 0..count {
        let peer = array(input)?;
        let event = array(input)?;
        let at_ms = i64::from_be_bytes(array(input)?);
        let (direct_echo, group_echo) = match array::<1>(input)?[0] {
            0 => (None, None),
            tag @ 1..=4 => {
                let lid = if tag >= 3 {
                    budget = budget.checked_sub(64).ok_or_else(invalid)?;
                    Some((array(input)?, array(input)?))
                } else {
                    None
                };
                (
                    Some(DirectEcho {
                        lid,
                        other_device: tag % 2 == 0,
                    }),
                    None,
                )
            }
            5 => {
                budget = budget.checked_sub(64).ok_or_else(invalid)?;
                (
                    None,
                    Some(GroupDeviceEcho {
                        authority: array(input)?,
                        authored_key: array(input)?,
                    }),
                )
            }
            _ => return Err(invalid()),
        };
        let (min, max) = if direct_echo.is_some() || group_echo.is_some() {
            (0, 0)
        } else {
            (29, 96)
        };
        let route = bytes(input, min, max, &mut budget)?;
        let label = String::from_utf8(bytes(input, 0, 120, &mut budget)?).map_err(|_| invalid())?;
        let body =
            String::from_utf8(bytes(input, 0, MAX_TEXT, &mut budget)?).map_err(|_| invalid())?;
        if peer == [0; 32] || event == [0; 32] || at_ms <= 0 {
            return Err(invalid());
        }
        let group_author = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                if budget < 32 {
                    return Err(invalid());
                }
                budget -= 32;
                let actor = array(input)?;
                if actor == [0; 32] || !label.is_empty() {
                    return Err(invalid());
                }
                let name =
                    String::from_utf8(bytes(input, 0, 120, &mut budget)?).map_err(|_| invalid())?;
                Some(GroupAuthor {
                    actor,
                    label: (!name.is_empty()).then_some(name),
                })
            }
            _ => return Err(invalid()),
        };
        let attachment = match array::<1>(input)?[0] {
            0 => None,
            tag => {
                let kind = MediaKind::read(tag)?;
                let n = u64::from_be_bytes(array(input)?);
                let seconds = u32::from_be_bytes(array(input)?);
                let media = DeclaredMedia {
                    kind,
                    byte_size: (n > 0).then_some(n),
                    duration_seconds: (seconds != 0).then_some(seconds),
                };
                if !media.valid(!body.is_empty()) {
                    return Err(invalid());
                }
                Some(media)
            }
        };
        let poll = Poll::read(input, &mut budget)?;
        let location = match array::<1>(input)?[0] {
            0 => None,
            1 => {
                budget = budget.checked_sub(8).ok_or_else(invalid)?;
                Some(Location {
                    latitude_e5: i32::from_be_bytes(array(input)?),
                    longitude_e5: i32::from_be_bytes(array(input)?),
                })
            }
            _ => return Err(invalid()),
        };
        let link_preview = LinkPreview::read(input, &mut budget)?;
        let reference = read_reference(input, &mut budget)?;
        let mentioned_you = match array::<1>(input)?[0] {
            0 => false,
            1 => true,
            _ => return Err(invalid()),
        };
        let row = Text {
            peer,
            event,
            route,
            label,
            group_author,
            mentioned_you,
            attachment,
            poll,
            location,
            link_preview,
            reference,
            direct_echo,
            group_echo,
            at_ms,
            body,
        };
        if !row.content_valid() {
            return Err(invalid());
        }
        rows.push(row);
    }
    let reaction_count = usize::from(u16::from_be_bytes(array(input)?));
    if reaction_count > MAX_BATCH
        || count + reaction_count > MAX_BATCH
        || reaction_count * REACTION_CHARGE > budget
    {
        return Err(invalid());
    }
    budget -= reaction_count * REACTION_CHARGE;
    let mut reactions = Vec::with_capacity(reaction_count);
    for _ in 0..reaction_count {
        reactions.push(Reaction::read(input)?);
    }
    let count_events = usize::from(u16::from_be_bytes(array(input)?));
    if count_events > MAX_BATCH
        || !(1..=MAX_BATCH).contains(&(count + reaction_count + count_events))
    {
        return Err(invalid());
    }
    let mut events = Vec::with_capacity(count_events);
    for _ in 0..count_events {
        events.push(Mutation::read(input, &mut budget)?);
    }
    Ok(Frame::Inbound {
        batch,
        rows,
        reactions,
        events,
    })
}

fn write_batch(
    output: &mut impl Write,
    batch: u64,
    rows: &[Text],
    reactions: &[Reaction],
    events: &[Mutation],
) -> io::Result<()> {
    if batch == 0
        || rows.len() > MAX_BATCH
        || reactions.len() > MAX_BATCH
        || events.len() > MAX_BATCH
        || !(1..=MAX_BATCH).contains(&(rows.len() + reactions.len() + events.len()))
        || rows.iter().map(Text::charge).sum::<usize>()
            + reactions.len() * REACTION_CHARGE
            + events.iter().map(Mutation::charge).sum::<usize>()
            > MAX_BYTES
        || !reactions.iter().all(Reaction::valid)
        || !events.iter().all(Mutation::valid)
        || rows.iter().any(|row| {
            !row.content_valid()
                || row
                    .attachment
                    .is_some_and(|media| !media.valid(!row.body.is_empty()))
                || row.label.len() > 120
                || row.at_ms <= 0
                || row.group_author.as_ref().is_some_and(|a| {
                    a.actor == [0; 32]
                        || !row.label.is_empty()
                        || a.label
                            .as_ref()
                            .is_some_and(|name| !(1..=120).contains(&name.len()))
                })
        })
    {
        return Err(invalid());
    }
    output.write_all(&[9])?;
    output.write_all(&batch.to_be_bytes())?;
    output.write_all(&(rows.len() as u16).to_be_bytes())?;
    for row in rows {
        output.write_all(&row.peer)?;
        output.write_all(&row.event)?;
        output.write_all(&row.at_ms.to_be_bytes())?;
        if let Some(echo) = row.direct_echo {
            let tag = 1 + u8::from(echo.other_device) + if echo.lid.is_some() { 2 } else { 0 };
            output.write_all(&[tag])?;
            if let Some((peer, key)) = echo.lid {
                output.write_all(&peer)?;
                output.write_all(&key)?;
            }
        } else if let Some(echo) = row.group_echo {
            output.write_all(&[5])?;
            output.write_all(&echo.authority)?;
            output.write_all(&echo.authored_key)?;
        } else {
            output.write_all(&[0])?;
        }
        write_bytes(output, &row.route)?;
        write_bytes(output, row.label.as_bytes())?;
        write_bytes(output, row.body.as_bytes())?;
        if let Some(author) = &row.group_author {
            output.write_all(&[1])?;
            output.write_all(&author.actor)?;
            write_bytes(
                output,
                author.label.as_deref().unwrap_or_default().as_bytes(),
            )?;
        } else {
            output.write_all(&[0])?;
        }
        if let Some(media) = row.attachment {
            output.write_all(&[media.kind as u8])?;
            output.write_all(&media.byte_size.unwrap_or(0).to_be_bytes())?;
            output.write_all(&media.duration_seconds.unwrap_or(0).to_be_bytes())?;
        } else {
            output.write_all(&[0])?;
        }
        Poll::write(row.poll.as_ref(), output)?;
        if let Some(location) = row.location {
            output.write_all(&[1])?;
            output.write_all(&location.latitude_e5.to_be_bytes())?;
            output.write_all(&location.longitude_e5.to_be_bytes())?;
        } else {
            output.write_all(&[0])?;
        }
        LinkPreview::write(row.link_preview.as_ref(), output)?;
        write_reference(output, row.reference.as_ref())?;
        output.write_all(&[u8::from(row.mentioned_you)])?;
    }
    output.write_all(&(reactions.len() as u16).to_be_bytes())?;
    for reaction in reactions {
        reaction.write(output)?;
    }
    output.write_all(&(events.len() as u16).to_be_bytes())?;
    for event in events {
        event.write(output)?;
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) enum Frame {
    ContactCardNotice(ContactCardNotice),
    ContactCardResult(ContactCardReply),
    PollVoteResult(PollVoteReply),
    PollPublishResult {
        sequence: u64,
        peer: Scope,
        outcome: SendOutcome,
    },
    AboutResult {
        sequence: u64,
        scope: Scope,
        kind: AboutKind,
        outcome: AboutOutcome,
    },
    ContactBlockResult {
        sequence: u64,
        peer: Scope,
        action: ContactBlockAction,
        outcome: ContactBlockOutcome,
    },
    GroupReceiptInfo {
        request: GroupReceiptQuery,
        counts: Option<GroupReceiptCounts>,
    },
    GroupMemberResult {
        sequence: u64,
        scope: Scope,
        peer: Scope,
        change: GroupMemberChange,
        outcome: GroupMemberOutcome,
    },
    GroupCreateResult {
        sequence: u64,
        scope: Scope,
        outcome: GroupCreateOutcome,
    },
    PhoneLookup {
        sequence: u64,
        scope: Scope,
        outcome: PhoneOutcome,
    },
    Qr {
        side: u16,
        valid_ms: u32,
        pixels: Vec<u8>,
    },
    PhoneCode(PhoneCode),
    PhonePairEnded(PhonePairEnd),
    Authenticating,
    Linked {
        scope: Scope,
        own_direct_reactor: Scope,
        self_chat_route: Option<SelfChatOffer>,
        unlink_ticket: Option<Scope>,
    },
    UnlinkResult {
        ticket: Scope,
        outcome: UnlinkOutcome,
    },
    Failed,
    TimedOut,
    NoSavedLink,
    SavedLinkExists,
    ReconnectRefused,
    LinkEnded(LinkEnd),
    Inbound {
        batch: u64,
        rows: Vec<Text>,
        reactions: Vec<Reaction>,
        events: Vec<Mutation>,
    },
    StoragePaused,
    Capturing(Scope),
    ContactBatch {
        batch: u64,
        rows: Vec<Contact>,
    },
    ContactsIncomplete,
    StarBatch {
        batch: u64,
        rows: Vec<StarChange>,
    },
    StarsIncomplete,
    ObservedInboxBatch {
        batch: u64,
        rows: Vec<InboxObservation>,
    },
    ObservedInboxIncomplete,
    SettingResult {
        sequence: u64,
        outcome: SettingOutcome,
    },
    MessageStarResult {
        sequence: u64,
        outcome: SettingOutcome,
    },
    MessageActionResult {
        sequence: u64,
        outcome: SendOutcome,
    },
    DirectRemovalResult {
        sequence: u64,
        outcome: SendOutcome,
    },
    PrivateRemovalsIncomplete,
    GroupJoinRequests(GroupJoinRequestsReply),
    OwnReadPrivacy(ReadPrivacyReply),
    BlockedContacts(BlockedContactsReply),
    DeviceInventory(DeviceInventoryReply),
    ContactAbout(ContactAboutReply),
    OwnDisplayName(DisplayNameReply),
    ReactionActors(ReactionActorReply),
    ContentShareResult(ContentShareReply),
    OwnReadPrivacyChanged(ReadPrivacyChangeReply),
    ReadReceiptResult {
        sequence: u64,
        outcome: SendOutcome,
    },
    GroupInfo {
        sequence: u64,
        peer: Scope,
        view: Option<GroupInfoData>,
    },
    GroupInvite {
        sequence: u64,
        scope: Scope,
        peer: Scope,
        invite: Option<InviteLink>,
    },
    GroupLeaveResult {
        sequence: u64,
        peer: Scope,
        outcome: GroupLeaveOutcome,
    },
    GroupPropertyResult {
        sequence: u64,
        peer: Scope,
        outcome: GroupPropertyOutcome,
    },
    OwnMutationResult {
        sequence: u64,
        outcome: SendOutcome,
    },
    SendPrepared {
        attempt: Attempt,
        peer: Scope,
        key: Scope,
        capsule: Vec<u8>,
    },
    Receipts(Vec<Receipt>),
    Activity {
        scope: Scope,
        rows: Vec<ActiveChat>,
    },
    CallObserved(CallObservation),
    OwnPinObservations {
        scope: Scope,
        rows: Vec<PinObservation>,
    },
    SharedWallpapers {
        scope: Scope,
        rows: Vec<SharedWallpaper>,
    },
    DirectTimers {
        scope: Scope,
        rows: Vec<DirectTimer>,
    },
    MediaReady {
        request: u64,
        available: bool,
    },
    MediaData {
        request: u64,
        data: Option<Vec<u8>>,
    },
    GroupVoiceVerdict {
        request: u64,
        until_ns: Option<u64>,
    },
    GroupBatch {
        batch: u64,
        rows: Vec<GroupChange>,
    },
    SendResult {
        attempt: Attempt,
        outcome: SendOutcome,
    },
}

fn pixels_len(side: u16, valid_ms: u32) -> io::Result<usize> {
    if !(21..=177).contains(&side) || (side - 21) % 4 != 0 || !(1..=MAX_QR_MS).contains(&valid_ms) {
        return Err(invalid());
    }
    Ok(usize::from(side) * usize::from(side))
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid Studio session record")
}

impl Frame {
    #[allow(dead_code, reason = "only Studio receives frame records")]
    #[deny(unreachable_patterns, reason = "duplicate frame tags break decoding")]
    pub(crate) fn read(input: &mut impl Read) -> io::Result<Self> {
        match array::<1>(input)?[0] {
            1 => {
                let side = u16::from_be_bytes(array(input)?);
                let valid_ms = u32::from_be_bytes(array(input)?);
                let mut pixels = vec![0; pixels_len(side, valid_ms)?];
                input.read_exact(&mut pixels)?;
                if pixels.iter().any(|p| *p > 1) {
                    return Err(invalid());
                }
                Ok(Self::Qr {
                    side,
                    valid_ms,
                    pixels,
                })
            }
            50 => Ok(Self::PhoneCode(PhoneCode::read(input)?)),
            51 => Ok(Self::PhonePairEnded(PhonePairEnd::read(input)?)),
            52 => Ok(Self::BlockedContacts(BlockedContactsReply::read(input)?)),
            60 => Ok(Self::DeviceInventory(DeviceInventoryReply::read(input)?)),
            62 => Ok(Self::ContactAbout(ContactAboutReply::read(input)?)),
            63 => {
                let (scope, rows) = wire_pin_observation::read(input)?;
                Ok(Self::OwnPinObservations { scope, rows })
            }
            53 => Ok(Self::OwnDisplayName(DisplayNameReply::read(input)?)),
            54 => Ok(Self::ReactionActors(ReactionActorReply::read(input)?)),
            55 => Ok(Self::ContentShareResult(ContentShareReply::read(input)?)),
            56 => Ok(Self::CallObserved(CallObservation::read(input)?)),
            57 => {
                let (scope, rows) = wire_shared_wallpaper::read(input)?;
                Ok(Self::SharedWallpapers { scope, rows })
            }
            59 => {
                let (scope, rows) = wire_direct_timer::read(input)?;
                Ok(Self::DirectTimers { scope, rows })
            }
            58 => {
                let request = u64::from_be_bytes(array(input)?);
                let until = u64::from_be_bytes(array(input)?);
                if request == 0 {
                    return Err(invalid());
                }
                Ok(Self::GroupVoiceVerdict {
                    request,
                    until_ns: (until != 0).then_some(until),
                })
            }
            2 => Ok(Self::Authenticating),
            3 => {
                let scope = array(input)?;
                let own_direct_reactor = array(input)?;
                if scope == [0; 32] || own_direct_reactor == [0; 32] {
                    return Err(invalid());
                }
                let ticket: Scope = array(input)?;
                let self_chat_route = match array::<1>(input)?[0] {
                    0 => None,
                    mode @ (1 | 2) => Some(SelfChatOffer {
                        capsule: bytes(input, 29, 96, &mut 96usize)?,
                        can_send: mode == 2,
                    }),
                    _ => return Err(invalid()),
                };
                Ok(Self::Linked {
                    scope,
                    own_direct_reactor,
                    self_chat_route,
                    unlink_ticket: (ticket != [0; 32]).then_some(ticket),
                })
            }
            4 => Ok(Self::Failed),
            5 => Ok(Self::TimedOut),
            6 => Ok(Self::NoSavedLink),
            7 => Ok(Self::SavedLinkExists),
            8 => Ok(Self::ReconnectRefused),
            61 => Ok(Self::LinkEnded(LinkEnd::read(input)?)),
            9 => read_batch(input),
            10 => Ok(Self::StoragePaused),
            13 => read_contacts(input),
            14 => Ok(Self::ContactsIncomplete),
            15 => read_groups(input),
            16 => {
                let attempt = array(input)?;
                let peer = array(input)?;
                let key = array(input)?;
                if attempt == [0; 16] || peer == [0; 32] || key == [0; 32] {
                    return Err(invalid());
                }
                let mut budget = 156;
                let capsule = bytes(input, 29, 156, &mut budget)?;
                Ok(Self::SendPrepared {
                    attempt,
                    peer,
                    key,
                    capsule,
                })
            }
            17 => read_receipts(input),
            12 => {
                let scope = array(input)?;
                if scope == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::Capturing(scope))
            }
            11 => {
                let attempt = array(input)?;
                if attempt == [0; 16] {
                    return Err(invalid());
                }
                Ok(Self::SendResult {
                    attempt,
                    outcome: SendOutcome::read(array::<1>(input)?[0])?,
                })
            }
            18 => {
                let request = u64::from_be_bytes(array(input)?);
                let available = array::<1>(input)?[0];
                if request == 0 || available > 1 {
                    return Err(invalid());
                }
                Ok(Self::MediaReady {
                    request,
                    available: available == 1,
                })
            }
            19 => {
                let request = u64::from_be_bytes(array(input)?);
                let len = u32::from_be_bytes(array(input)?) as usize;
                if request == 0 || len > MAX_DOWNLOAD {
                    return Err(invalid());
                }
                let data = if len == 0 {
                    None
                } else {
                    let mut bounded = vec![0; len];
                    input.read_exact(&mut bounded)?;
                    Some(bounded)
                };
                Ok(Self::MediaData { request, data })
            }
            20 => {
                let scope = array(input)?;
                let count = usize::from(array::<1>(input)?[0]);
                if scope == [0; 32] || count > MAX_ACTIVITY {
                    return Err(invalid());
                }
                let mut rows = Vec::with_capacity(count);
                for _ in 0..count {
                    rows.push(ActiveChat::read(input)?);
                }
                Ok(Self::Activity { scope, rows })
            }
            21 => {
                let batch = u64::from_be_bytes(array(input)?);
                let count = usize::from(array::<1>(input)?[0]);
                if batch == 0 || !(1..=MAX_STAR_CHANGES).contains(&count) {
                    return Err(invalid());
                }
                let mut rows = Vec::with_capacity(count);
                for _ in 0..count {
                    rows.push(StarChange::read(input)?);
                }
                Ok(Self::StarBatch { batch, rows })
            }
            22 => Ok(Self::StarsIncomplete),
            23 => {
                let batch = u64::from_be_bytes(array(input)?);
                let count = usize::from(array::<1>(input)?[0]);
                if batch == 0 || !(1..=MAX_INBOX_CHANGES).contains(&count) {
                    return Err(invalid());
                }
                let mut rows = Vec::with_capacity(count);
                for _ in 0..count {
                    rows.push(InboxObservation::read(input)?);
                }
                Ok(Self::ObservedInboxBatch { batch, rows })
            }
            24 => Ok(Self::ObservedInboxIncomplete),
            25 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                Ok(Self::SettingResult {
                    sequence,
                    outcome: SettingOutcome::read(array::<1>(input)?[0])?,
                })
            }
            26 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                Ok(Self::MessageStarResult {
                    sequence,
                    outcome: SettingOutcome::read(array::<1>(input)?[0])?,
                })
            }
            27 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                Ok(Self::MessageActionResult {
                    sequence,
                    outcome: SendOutcome::read(array::<1>(input)?[0])?,
                })
            }
            41 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let scope = array(input)?;
                let peer = array(input)?;
                if sequence == 0 || scope == [0; 32] || peer == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::GroupInvite {
                    sequence,
                    scope,
                    peer,
                    invite: InviteLink::read(input)?,
                })
            }
            42 => Ok(Self::PollVoteResult(PollVoteReply::read(input)?)),
            43 => Ok(Self::ContactCardNotice(ContactCardNotice::read(input)?)),
            44 => Ok(Self::ContactCardResult(ContactCardReply::read(input)?)),
            45 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                let outcome = SendOutcome::read(array::<1>(input)?[0])?;
                Ok(Self::DirectRemovalResult { sequence, outcome })
            }
            46 => Ok(Self::PrivateRemovalsIncomplete),
            47 => Ok(Self::GroupJoinRequests(GroupJoinRequestsReply::read(
                input,
            )?)),
            48 => Ok(Self::OwnReadPrivacy(ReadPrivacyReply::read(input)?)),
            49 => Ok(Self::OwnReadPrivacyChanged(ReadPrivacyChangeReply::read(
                input,
            )?)),
            40 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let peer = array(input)?;
                let outcome = SendOutcome::read(array::<1>(input)?[0])?;
                if sequence == 0 || peer == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::PollPublishResult {
                    sequence,
                    peer,
                    outcome,
                })
            }
            39 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let scope = array(input)?;
                let kind = AboutKind::read(input)?;
                let outcome = match array::<1>(input)?[0] {
                    1 => AboutOutcome::NotStarted,
                    2 => AboutOutcome::Acknowledged,
                    3 => AboutOutcome::Unknown,
                    _ => return Err(invalid()),
                };
                if sequence == 0 || scope == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::AboutResult {
                    sequence,
                    scope,
                    kind,
                    outcome,
                })
            }
            38 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let peer = array(input)?;
                let action = match array::<1>(input)?[0] {
                    1 => ContactBlockAction::Block,
                    2 => ContactBlockAction::Unblock,
                    _ => return Err(invalid()),
                };
                let outcome = match array::<1>(input)?[0] {
                    1 => ContactBlockOutcome::NotStarted,
                    2 => ContactBlockOutcome::Acknowledged,
                    3 => ContactBlockOutcome::Unknown,
                    _ => return Err(invalid()),
                };
                if sequence == 0 || peer == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::ContactBlockResult {
                    sequence,
                    peer,
                    action,
                    outcome,
                })
            }
            37 => Ok(Self::GroupReceiptInfo {
                request: GroupReceiptQuery::read(input)?,
                counts: GroupReceiptCounts::read(input)?,
            }),
            36 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let scope = array(input)?;
                let peer = array(input)?;
                if sequence == 0 || scope == [0; 32] || peer == [0; 32] {
                    return Err(invalid());
                }
                let [change, outcome] = array::<2>(input)?;
                let change = GroupMemberChange::read(change)?;
                let outcome = GroupMemberOutcome::read(outcome)?;
                if !outcome.valid_for(change) {
                    return Err(invalid());
                }
                Ok(Self::GroupMemberResult {
                    sequence,
                    scope,
                    peer,
                    change,
                    outcome,
                })
            }
            35 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let scope = array(input)?;
                if sequence == 0 || scope == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::GroupCreateResult {
                    sequence,
                    scope,
                    outcome: GroupCreateOutcome::read(input)?,
                })
            }
            34 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let peer = array(input)?;
                if sequence == 0 || peer == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::GroupLeaveResult {
                    sequence,
                    peer,
                    outcome: GroupLeaveOutcome::read(input)?,
                })
            }
            33 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let scope = array(input)?;
                if sequence == 0 || scope == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::PhoneLookup {
                    sequence,
                    scope,
                    outcome: PhoneOutcome::read(input)?,
                })
            }
            32 => {
                let ticket = array(input)?;
                if ticket == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::UnlinkResult {
                    ticket,
                    outcome: UnlinkOutcome::read(array::<1>(input)?[0])?,
                })
            }
            31 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                Ok(Self::ReadReceiptResult {
                    sequence,
                    outcome: SendOutcome::read(array::<1>(input)?[0])?,
                })
            }
            30 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let peer = array(input)?;
                if sequence == 0 || peer == [0; 32] {
                    return Err(invalid());
                }
                Ok(Self::GroupPropertyResult {
                    sequence,
                    peer,
                    outcome: GroupPropertyOutcome::read(array::<1>(input)?[0])?,
                })
            }
            29 => {
                let sequence = u64::from_be_bytes(array(input)?);
                let peer = array(input)?;
                if sequence == 0 || peer == [0; 32] {
                    return Err(invalid());
                }
                let view = match array::<1>(input)?[0] {
                    0 => None,
                    1 => Some(GroupInfoData::read(input)?),
                    _ => return Err(invalid()),
                };
                Ok(Self::GroupInfo {
                    sequence,
                    peer,
                    view,
                })
            }
            28 => {
                let sequence = u64::from_be_bytes(array(input)?);
                if sequence == 0 {
                    return Err(invalid());
                }
                Ok(Self::OwnMutationResult {
                    sequence,
                    outcome: SendOutcome::read(array::<1>(input)?[0])?,
                })
            }
            _ => Err(invalid()),
        }
    }

    #[allow(dead_code, reason = "only the isolated worker writes frame records")]
    pub(crate) fn write(&self, output: &mut impl Write) -> io::Result<()> {
        match self {
            Self::Qr {
                side,
                valid_ms,
                pixels,
            } => {
                if pixels.len() != pixels_len(*side, *valid_ms)? || pixels.iter().any(|p| *p > 1) {
                    return Err(invalid());
                }
                output.write_all(&[1])?;
                output.write_all(&side.to_be_bytes())?;
                output.write_all(&valid_ms.to_be_bytes())?;
                output.write_all(pixels)?;
            }
            Self::PhoneCode(code) => {
                output.write_all(&[50])?;
                code.write(output)?;
            }
            Self::PhonePairEnded(end) => {
                output.write_all(&[51])?;
                end.write(output)?;
            }
            Self::Authenticating => output.write_all(&[2])?,
            Self::Linked {
                scope,
                own_direct_reactor,
                self_chat_route,
                unlink_ticket,
            } => {
                if *scope == [0; 32]
                    || *own_direct_reactor == [0; 32]
                    || *unlink_ticket == Some([0; 32])
                    || self_chat_route
                        .as_ref()
                        .is_some_and(|route| !(29..=96).contains(&route.capsule.len()))
                {
                    return Err(invalid());
                }
                output.write_all(&[3])?;
                output.write_all(scope)?;
                output.write_all(own_direct_reactor)?;
                output.write_all(&unlink_ticket.unwrap_or([0; 32]))?;
                if let Some(route) = self_chat_route {
                    output.write_all(&[if route.can_send { 2 } else { 1 }])?;
                    write_bytes(output, &route.capsule)?;
                } else {
                    output.write_all(&[0])?;
                }
            }
            Self::PhoneLookup {
                sequence,
                scope,
                outcome,
            } => {
                if *sequence == 0 || *scope == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[33])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(scope)?;
                outcome.write(output)?;
            }
            Self::UnlinkResult { ticket, outcome } => {
                if *ticket == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[32])?;
                output.write_all(ticket)?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::Failed => output.write_all(&[4])?,
            Self::TimedOut => output.write_all(&[5])?,
            Self::NoSavedLink => output.write_all(&[6])?,
            Self::SavedLinkExists => output.write_all(&[7])?,
            Self::ReconnectRefused => output.write_all(&[8])?,
            Self::LinkEnded(end) => {
                output.write_all(&[61])?;
                end.write(output)?;
            }
            Self::Inbound {
                batch,
                rows,
                reactions,
                events,
            } => write_batch(output, *batch, rows, reactions, events)?,
            Self::StoragePaused => output.write_all(&[10])?,
            Self::ContactBatch { batch, rows } => write_contacts(output, *batch, rows)?,
            Self::ContactsIncomplete => output.write_all(&[14])?,
            Self::StarBatch { batch, rows } => {
                if *batch == 0
                    || !(1..=MAX_STAR_CHANGES).contains(&rows.len())
                    || !rows.iter().all(StarChange::valid)
                {
                    return Err(invalid());
                }
                output.write_all(&[21])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[rows.len() as u8])?;
                for row in rows {
                    row.write(output)?;
                }
            }
            Self::StarsIncomplete => output.write_all(&[22])?,
            Self::ObservedInboxBatch { batch, rows } => {
                if *batch == 0
                    || !(1..=MAX_INBOX_CHANGES).contains(&rows.len())
                    || !rows.iter().all(InboxObservation::valid)
                {
                    return Err(invalid());
                }
                output.write_all(&[23])?;
                output.write_all(&batch.to_be_bytes())?;
                output.write_all(&[rows.len() as u8])?;
                for row in rows {
                    row.write(output)?;
                }
            }
            Self::ObservedInboxIncomplete => output.write_all(&[24])?,
            Self::MessageActionResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[27])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::MessageStarResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[26])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::SettingResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[25])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::DirectRemovalResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[45])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[outcome.tag()])?;
            }
            Self::PrivateRemovalsIncomplete => output.write_all(&[46])?,
            Self::ReadReceiptResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[31])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::GroupMemberResult {
                sequence,
                scope,
                peer,
                change,
                outcome,
            } => {
                if *sequence == 0
                    || *scope == [0; 32]
                    || *peer == [0; 32]
                    || !outcome.valid_for(*change)
                {
                    return Err(invalid());
                }
                output.write_all(&[36])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(scope)?;
                output.write_all(peer)?;
                output.write_all(&[*change as u8, *outcome as u8])?;
            }
            Self::OwnReadPrivacyChanged(reply) => {
                output.write_all(&[49])?;
                reply.write(output)?;
            }
            Self::ContactAbout(reply) => {
                output.write_all(&[62])?;
                reply.write(output)?;
            }
            Self::DeviceInventory(reply) => {
                output.write_all(&[60])?;
                reply.write(output)?;
            }
            Self::BlockedContacts(reply) => {
                output.write_all(&[52])?;
                reply.write(output)?;
            }
            Self::OwnDisplayName(reply) => {
                output.write_all(&[53])?;
                reply.write(output)?;
            }
            Self::ReactionActors(reply) => {
                output.write_all(&[54])?;
                reply.write(output)?;
            }
            Self::ContentShareResult(reply) => {
                output.write_all(&[55])?;
                reply.write(output)?;
            }
            Self::OwnPinObservations { scope, rows } => {
                output.write_all(&[63])?;
                wire_pin_observation::write(output, *scope, rows)?;
            }
            Self::CallObserved(call) => {
                output.write_all(&[56])?;
                call.write(output)?;
            }
            Self::SharedWallpapers { scope, rows } => {
                output.write_all(&[57])?;
                wire_shared_wallpaper::write(output, *scope, rows)?;
            }
            Self::DirectTimers { scope, rows } => {
                output.write_all(&[59])?;
                wire_direct_timer::write(output, *scope, rows)?;
            }
            Self::OwnReadPrivacy(reply) => {
                output.write_all(&[48])?;
                reply.write(output)?;
            }
            Self::GroupJoinRequests(reply) => {
                output.write_all(&[47])?;
                reply.write(output)?;
            }
            Self::GroupInvite {
                sequence,
                scope,
                peer,
                invite,
            } => {
                if *sequence == 0 || *scope == [0; 32] || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[41])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(scope)?;
                output.write_all(peer)?;
                InviteLink::write(invite.as_ref(), output)?;
            }
            Self::GroupCreateResult {
                sequence,
                scope,
                outcome,
            } => {
                if *sequence == 0 || *scope == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[35])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(scope)?;
                outcome.write(output)?;
            }
            Self::GroupLeaveResult {
                sequence,
                peer,
                outcome,
            } => {
                if *sequence == 0 || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[34])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(peer)?;
                outcome.write(output)?;
            }
            Self::GroupPropertyResult {
                sequence,
                peer,
                outcome,
            } => {
                if *sequence == 0 || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[30])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(peer)?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::ContactCardNotice(notice) => {
                output.write_all(&[43])?;
                notice.write(output)?;
            }
            Self::ContactCardResult(reply) => {
                output.write_all(&[44])?;
                reply.write(output)?;
            }
            Self::PollVoteResult(reply) => {
                if !reply.valid() {
                    return Err(invalid());
                }
                output.write_all(&[42])?;
                reply.write(output)?;
            }
            Self::PollPublishResult {
                sequence,
                peer,
                outcome,
            } => {
                if *sequence == 0 || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[40])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(peer)?;
                output.write_all(&[outcome.tag()])?;
            }
            Self::AboutResult {
                sequence,
                scope,
                kind,
                outcome,
            } => {
                if *sequence == 0 || *scope == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[39])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(scope)?;
                output.write_all(&[*kind as u8, *outcome as u8])?;
            }
            Self::ContactBlockResult {
                sequence,
                peer,
                action,
                outcome,
            } => {
                if *sequence == 0 || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[38])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(peer)?;
                output.write_all(&[*action as u8, *outcome as u8])?;
            }
            Self::GroupReceiptInfo { request, counts } => {
                output.write_all(&[37])?;
                request.write(output)?;
                GroupReceiptCounts::write(*counts, output)?;
            }
            Self::GroupInfo {
                sequence,
                peer,
                view,
            } => {
                if *sequence == 0 || *peer == [0; 32] {
                    return Err(invalid());
                }
                output.write_all(&[29])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(peer)?;
                output.write_all(&[u8::from(view.is_some())])?;
                if let Some(view) = view {
                    view.write(output)?;
                }
            }
            Self::OwnMutationResult { sequence, outcome } => {
                if *sequence == 0 {
                    return Err(invalid());
                }
                output.write_all(&[28])?;
                output.write_all(&sequence.to_be_bytes())?;
                output.write_all(&[*outcome as u8])?;
            }
            Self::SendPrepared {
                attempt,
                peer,
                key,
                capsule,
            } => {
                if !(29..=156).contains(&capsule.len()) {
                    return Err(invalid());
                }
                output.write_all(&[16])?;
                output.write_all(attempt)?;
                output.write_all(peer)?;
                output.write_all(key)?;
                write_bytes(output, capsule)?;
            }
            Self::Activity { scope, rows } => {
                if *scope == [0; 32]
                    || rows.len() > MAX_ACTIVITY
                    || !rows.iter().all(ActiveChat::valid)
                {
                    return Err(invalid());
                }
                output.write_all(&[20])?;
                output.write_all(scope)?;
                output.write_all(&[rows.len() as u8])?;
                for row in rows {
                    row.write(output)?;
                }
            }
            Self::MediaReady { request, available } => {
                if *request == 0 {
                    return Err(invalid());
                }
                output.write_all(&[18])?;
                output.write_all(&request.to_be_bytes())?;
                output.write_all(&[u8::from(*available)])?;
            }
            Self::GroupVoiceVerdict { request, until_ns } => {
                if *request == 0 || *until_ns == Some(0) {
                    return Err(invalid());
                }
                output.write_all(&[58])?;
                output.write_all(&request.to_be_bytes())?;
                output.write_all(&until_ns.unwrap_or(0).to_be_bytes())?;
            }
            Self::MediaData { request, data } => {
                if *request == 0
                    || data
                        .as_ref()
                        .is_some_and(|b| !(1..=MAX_DOWNLOAD).contains(&b.len()))
                {
                    return Err(invalid());
                }
                output.write_all(&[19])?;
                output.write_all(&request.to_be_bytes())?;
                output.write_all(&(data.as_ref().map_or(0, Vec::len) as u32).to_be_bytes())?;
                if let Some(bytes) = data {
                    output.write_all(bytes)?;
                }
            }
            Self::Receipts(rows) => {
                if !(1..=MAX_RECEIPTS).contains(&rows.len()) {
                    return Err(invalid());
                }
                output.write_all(&[17, rows.len() as u8])?;
                for row in rows {
                    output.write_all(&row.peer)?;
                    output.write_all(&row.key)?;
                    output.write_all(&[row.evidence as u8])?;
                }
            }
            Self::GroupBatch { batch, rows } => write_groups(output, *batch, rows)?,
            Self::Capturing(scope) => {
                output.write_all(&[12])?;
                output.write_all(scope)?;
            }
            Self::SendResult { attempt, outcome } => {
                output.write_all(&[11])?;
                output.write_all(attempt)?;
                output.write_all(&[outcome.tag()])?;
            }
        }
        output.flush()
    }
}
