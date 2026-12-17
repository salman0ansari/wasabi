use std::time::{Duration, Instant};
use wasabi_backend::whatsapp_text::compose_drafts::{
    Route as ComposeRoute, Snapshot as ComposeDraft, Version as ComposeVersion,
};
use wasabi_backend::whatsapp_text::inbox_settings as observed_inbox;
use wasabi_backend::whatsapp_text::lifecycle::{self, Change, Delta};
use wasabi_backend::whatsapp_text::link_previews;
use wasabi_backend::whatsapp_text::media::{DeclaredMedia, LinkedMediaReference, MediaKind, shelf};
use wasabi_backend::whatsapp_text::outgoing_reactions as outgoing;
use wasabi_backend::whatsapp_text::own_mutations as own;
use wasabi_backend::whatsapp_text::reaction_details;
use wasabi_backend::whatsapp_text::receipts::{Evidence, Receipt};
use wasabi_backend::whatsapp_text::relations::{
    QuoteChoice, QuoteReview, Reaction, Reference, Target, TargetKind,
};
use wasabi_backend::whatsapp_text::stars::{
    AuthorizedStar, Choice, Cursor, Observation, Page, StarChoice, StarReview,
    account as account_stars,
};
use wasabi_backend::whatsapp_text::unread;
use wasabi_backend::whatsapp_text::{
    GroupAuthor,
    groups::{Fact, GroupChange, GroupFacts},
};

use wasabi_backend::{
    Error as StoreError,
    application::{Error, Ticket},
    whatsapp_text::{
        Attempt, AuthorizeText, AuthorizedText, LinkedChat, LinkedCommit, LinkedText, Scope,
        SendTarget, Submission,
    },
};

use wasabi_backend::whatsapp_text::contacts::{
    ContactChange, ContactChoice, LinkedDirectory, SavedContact,
};

use crate::{
    model::{Chat, Model},
    whatsapp_link::wire::{self, Text},
};

use super::DurableText;

pub(super) struct DraftBadges {
    dirty: std::cell::Cell<bool>,
    pending: Option<Ticket<Vec<ComposeRoute>>>,
    known: std::collections::BTreeMap<i64, ComposeRoute>,
}

impl Default for DraftBadges {
    fn default() -> Self {
        Self {
            dirty: std::cell::Cell::new(true),
            pending: None,
            known: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LinkedRoute {
    pub(crate) account: Scope,
    pub(crate) peer: Scope,
    pub(crate) group: bool,
}

fn project_target(wire: wire::Target) -> Target {
    Target {
        kind: if wire.outgoing {
            TargetKind::Outgoing
        } else {
            TargetKind::Incoming
        },
        key: wire.key,
    }
}

impl DurableText {
    pub(super) fn initialize_whatsapp_chats(&mut self, model: &mut Model) -> Result<(), Error> {
        for chat in self.app.linked_whatsapp_chats()?.wait()? {
            self.attach_whatsapp_chat(model, chat);
        }
        Ok(())
    }

    pub(crate) fn admit_whatsapp_text(
        &self,
        account: Scope,
        rows: Vec<Text>,
        reactions: Vec<wire::Reaction>,
        events: Vec<wire::Mutation>,
        notices: Option<wasabi_backend::whatsapp_text::notifications::Window>,
    ) -> Result<Ticket<LinkedCommit>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        let rows = rows
            .into_iter()
            .map(|row| LinkedText {
                peer: row.peer,
                event: row.event,
                route: row.route,
                label: row.label,
                group_author: row.group_author.map(|a| GroupAuthor {
                    actor: a.actor,
                    label: a.label,
                    replyable: false,
                }),
                mentioned_you: row.mentioned_you,
                attachment: row.attachment.map(|media| DeclaredMedia {
                    kind: match media.kind {
                        crate::whatsapp_link::wire::MediaKind::ImageJpeg => MediaKind::ImageJpeg,
                        crate::whatsapp_link::wire::MediaKind::ImagePng => MediaKind::ImagePng,
                        crate::whatsapp_link::wire::MediaKind::Pdf => MediaKind::Pdf,
                        crate::whatsapp_link::wire::MediaKind::AudioOpus => MediaKind::AudioOpus,
                        crate::whatsapp_link::wire::MediaKind::VoiceOpus => MediaKind::VoiceOpus,
                        crate::whatsapp_link::wire::MediaKind::StickerWebp => {
                            MediaKind::StickerWebp
                        }
                        crate::whatsapp_link::wire::MediaKind::VideoMp4 => MediaKind::VideoMp4,
                    },
                    byte_size: media.byte_size,
                    duration_seconds: media.duration_seconds,
                }),
                poll: row
                    .poll
                    .map(|poll| wasabi_backend::whatsapp_text::polls::Definition {
                        question: poll.question,
                        options: poll.options,
                        selectable: poll.selectable,
                    }),
                location: row.location.map(|p| {
                    wasabi_backend::whatsapp_text::locations::Coordinates {
                        latitude_e5: p.latitude_e5,
                        longitude_e5: p.longitude_e5,
                    }
                }),
                link_preview: row.link_preview.map(|preview| {
                    wasabi_backend::whatsapp_text::link_previews::Preview {
                        host: preview.host,
                        title: preview.title,
                        summary: preview.summary,
                    }
                }),
                reference: row.reference.map(|r| Reference {
                    identity: r.identity,
                    quote: r.quote.map(project_target),
                    reply_capsule: r.reply_capsule,
                    forwarded: r.forwarded,
                }),
                direct_echo: row.direct_echo.map(|echo| {
                    wasabi_backend::whatsapp_text::device_echo::DirectEcho {
                        lid: echo.lid,
                        other_device: echo.other_device,
                    }
                }),
                group_echo: row.group_echo.map(|echo| echo.authored_key),
                at_ms: row.at_ms,
                body: row.body,
            })
            .collect();
        let reactions = reactions
            .into_iter()
            .map(|r| Reaction {
                peer: r.peer,
                event: r.event,
                group: r.group,
                actor: r.actor,
                target: project_target(r.target),
                server_ms: r.server_ms,
                authored_ms: r.authored_ms,
                glyph: r.glyph,
            })
            .collect();
        let events = events
            .into_iter()
            .map(|event| lifecycle::Event {
                peer: event.peer,
                key: event.key,
                target: event.target,
                group: event.group,
                own: event.own,
                device_revoke: event.device_revoke,
                group_echo_target: event.group_echo_target,
                server_ms: event.server_ms,
                authored_ms: event.authored_ms,
                action: match event.action {
                    wire::MutationAction::Edit(text) => lifecycle::Action::Edit(text),
                    wire::MutationAction::Revoke => lifecycle::Action::Revoke,
                    wire::MutationAction::RemovedForMe => lifecycle::Action::RemovedForMe,
                },
            })
            .collect();
        self.app
            .ingest_whatsapp_text(account, rows, reactions, events, notices)
    }

    pub(crate) fn admit_observed_inbox(
        &self,
        account: Scope,
        rows: Vec<wire::InboxObservation>,
    ) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.store_whatsapp_inbox_settings(
            account,
            rows.into_iter()
                .map(|row| observed_inbox::Observation {
                    peer: row.peer,
                    group: row.group,
                    field: match row.field {
                        wire::ObservedField::Archive => observed_inbox::Field::Archive,
                        wire::ObservedField::Pin => observed_inbox::Field::Pin,
                        wire::ObservedField::Mute => observed_inbox::Field::Mute,
                        wire::ObservedField::Read => observed_inbox::Field::Read,
                    },
                    version_ms: row.version_ms,
                    enabled: row.enabled,
                    mute_until_ms: row.mute_until_ms,
                })
                .collect(),
        )
    }

    pub(crate) fn mark_observed_inbox_gap(&self, account: Scope) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.mark_whatsapp_inbox_gap(account)
    }

    pub(crate) fn authorize_linked_setting(
        &self,
        account: Scope,
        chat: u64,
        choice: observed_inbox::SettingChoice,
        title: String,
        setting: observed_inbox::Setting,
    ) -> Result<Ticket<observed_inbox::AuthorizedSetting>, Error> {
        if !self.is_workspace() || self.broken || self.whatsapp_chat_scope(chat) != Some(account) {
            return Err(StoreError::MissingReference.into());
        }
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        self.app
            .authorize_whatsapp_setting(account, chat, choice, title, setting)
    }

    pub(crate) fn observed_inbox_page(
        &self,
        account: Scope,
        filter: observed_inbox::Filter,
        before: Option<observed_inbox::Cursor>,
        suppress: bool,
    ) -> Result<Ticket<observed_inbox::Page>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app
            .whatsapp_inbox_settings(account, filter, before, suppress)
    }

    pub(crate) fn admit_whatsapp_stars(
        &self,
        account: Scope,
        rows: Vec<wire::StarChange>,
    ) -> Result<Ticket<u64>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.store_whatsapp_stars(
            account,
            rows.into_iter()
                .map(|row| Observation {
                    peer: row.peer,
                    target: project_target(row.target),
                    version_ms: row.version_ms,
                    starred: row.starred,
                    group_own: row.group_own,
                })
                .collect(),
        )
    }

    pub(crate) fn mark_whatsapp_star_gap(&self, account: Scope) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.mark_whatsapp_star_gap(account)
    }

    pub(crate) fn review_own_forward(
        &self,
        chat: u64,
        message: u64,
        account: Scope,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::own_forward::Review>, Error> {
        let route = self
            .whatsapp_compose_route(chat)
            .filter(|route| !route.group && route.account == account && route.peer != account)
            .ok_or(StoreError::MissingReference)?;
        self.app.review_own_forward(
            route,
            i64::try_from(message).map_err(|_| StoreError::MissingReference)?,
        )
    }

    pub(crate) fn authorize_own_private_removal(
        &self,
        source: wasabi_backend::whatsapp_text::own_forward::Source,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::own_forward::AuthorizedPrivateRemoval>, Error>
    {
        let route = source.route();
        if self.whatsapp_compose_route(
            u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?,
        ) != Some(route)
            || route.group
            || route.account == route.peer
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.authorize_own_private_removal(source)
    }

    pub(crate) fn authorize_own_forward(
        &self,
        source: wasabi_backend::whatsapp_text::own_forward::Source,
        destination: ComposeRoute,
        label: String,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::own_forward::Authorized>, Error> {
        let route = source.route();
        if self.whatsapp_compose_route(
            u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?,
        ) != Some(route)
            || self.whatsapp_compose_route(
                u64::try_from(destination.conversation)
                    .map_err(|_| StoreError::MissingReference)?,
            ) != Some(destination)
            || route.account != destination.account
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.authorize_own_forward(
            source,
            destination.conversation,
            SendTarget {
                peer: destination.peer,
                group: destination.group,
                label,
            },
        )
    }

    pub(crate) fn authorize_own_group_forward(
        &self,
        source: wasabi_backend::whatsapp_text::own_forward::Source,
        destination: ComposeRoute,
        label: String,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::own_forward::Authorized>, Error> {
        let route = source.route();
        if route.group
            || !destination.group
            || route.account != destination.account
            || route.peer == destination.peer
            || self.whatsapp_compose_route(
                u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?,
            ) != Some(route)
            || self.whatsapp_compose_route(
                u64::try_from(destination.conversation)
                    .map_err(|_| StoreError::MissingReference)?,
            ) != Some(destination)
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.authorize_own_group_forward(
            source,
            destination.conversation,
            SendTarget {
                peer: destination.peer,
                group: true,
                label,
            },
        )
    }

    pub(crate) fn review_linked_own(
        &self,
        scope: Scope,
        chat: u64,
        message: u64,
        kind: own::Kind,
    ) -> Result<Ticket<own::Review>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.is_whatsapp_group(chat)
            || self.whatsapp_chat_scope(chat) != Some(scope)
        {
            return Err(StoreError::MissingReference.into());
        }
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app
            .review_whatsapp_own(scope, chat as i64, message, kind)
    }

    pub(crate) fn authorize_linked_own(
        &self,
        scope: Scope,
        chat: u64,
        choice: own::Choice,
        action: own::Action,
    ) -> Result<Ticket<own::Authorized>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.is_whatsapp_group(chat)
            || self.whatsapp_chat_scope(chat) != Some(scope)
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app
            .authorize_whatsapp_own(scope, chat as i64, choice, action)
    }

    pub(crate) fn review_linked_read_receipt(
        &self,
        account: Scope,
        peer: Scope,
        chat: u64,
        message: u64,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::read_receipt::Review>, Error> {
        let chat = self.star_chat(account, chat)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app
            .review_whatsapp_read_receipt(account, peer, chat, message)
    }

    pub(crate) fn authorize_linked_read_receipt(
        &self,
        account: Scope,
        peer: Scope,
        chat: u64,
        choice: wasabi_backend::whatsapp_text::read_receipt::Choice,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::read_receipt::Authorized>, Error> {
        self.app.authorize_whatsapp_read_receipt(
            account,
            peer,
            self.star_chat(account, chat)?,
            choice,
        )
    }

    pub(crate) fn review_linked_reaction_details(
        &self,
        chat: u64,
        message: u64,
        include_names: bool,
    ) -> Result<Ticket<reaction_details::Lookup>, Error> {
        let route = self
            .whatsapp_compose_route(chat)
            .ok_or(StoreError::MissingReference)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app
            .whatsapp_reaction_details_lookup(route, message, include_names)
    }

    pub(crate) fn linked_reaction_details(
        &self,
        lookup: reaction_details::Lookup,
        matches: reaction_details::ActorMatches,
    ) -> Result<Ticket<reaction_details::Details>, Error> {
        let chat =
            u64::try_from(lookup.route().conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(lookup.route()) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_reaction_details(lookup, matches)
    }

    pub(crate) fn review_linked_message_action(
        &self,
        account: Scope,
        chat: u64,
        message: u64,
        direct_reactor: Option<Scope>,
    ) -> Result<Ticket<outgoing::MessageReview>, Error> {
        let (chat, group) = self.reaction_chat(account, chat)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app
            .review_whatsapp_message_action(account, chat, message, group, direct_reactor)
    }

    pub(crate) fn authorize_linked_message_action(
        &self,
        account: Scope,
        chat: u64,
        choice: outgoing::MessageChoice,
        action: outgoing::MessageAction,
    ) -> Result<Ticket<outgoing::AuthorizedMessageAction>, Error> {
        self.app.authorize_whatsapp_message_action(
            account,
            self.reaction_chat(account, chat)?.0,
            choice,
            action,
        )
    }

    fn reaction_chat(&self, account: Scope, chat: u64) -> Result<(i64, bool), Error> {
        if !self.is_workspace() || self.broken || self.archived_locally(chat) {
            return Err(StoreError::MissingReference.into());
        }
        let route = self
            .whatsapp_chat_route(chat)
            .filter(|route| route.account == account)
            .ok_or(StoreError::MissingReference)?;
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        Ok((chat, route.group))
    }

    pub(crate) fn review_linked_star(
        &self,
        account: Scope,
        chat: u64,
        message: u64,
    ) -> Result<Ticket<StarReview>, Error> {
        let chat = self.star_chat(account, chat)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app.review_whatsapp_star(account, chat, message)
    }

    pub(crate) fn authorize_linked_star(
        &self,
        account: Scope,
        chat: u64,
        choice: StarChoice,
        starred: bool,
    ) -> Result<Ticket<AuthorizedStar>, Error> {
        self.app
            .authorize_whatsapp_star(account, self.star_chat(account, chat)?, choice, starred)
    }

    pub(crate) fn whatsapp_stars(
        &self,
        account: Scope,
        chat: u64,
        before: Option<Cursor>,
    ) -> Result<Ticket<Page>, Error> {
        self.app
            .whatsapp_stars(account, self.star_chat(account, chat)?, before)
    }

    pub(crate) fn view_whatsapp_star(
        &self,
        account: Scope,
        chat: u64,
        choice: Choice,
    ) -> Result<Ticket<wasabi_backend::MessageContext>, Error> {
        self.app
            .view_whatsapp_star(account, self.star_chat(account, chat)?, choice)
    }

    pub(crate) fn whatsapp_account_stars(
        &self,
        account: Scope,
        before: Option<account_stars::Cursor>,
    ) -> Result<Ticket<account_stars::Page>, Error> {
        if !self.is_workspace() || self.broken || account == [0; 32] {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_account_stars(account, before)
    }

    pub(crate) fn view_whatsapp_account_star(
        &self,
        account: Scope,
        choice: account_stars::Choice,
    ) -> Result<Ticket<account_stars::View>, Error> {
        if !self.is_workspace() || self.broken || account == [0; 32] {
            return Err(StoreError::MissingReference.into());
        }
        self.app.view_whatsapp_account_star(account, choice)
    }

    fn star_chat(&self, account: Scope, chat: u64) -> Result<i64, Error> {
        if !self.is_workspace() || self.broken || self.whatsapp_chat_scope(chat) != Some(account) {
            return Err(StoreError::MissingReference.into());
        }
        i64::try_from(chat).map_err(|_| StoreError::MissingReference.into())
    }

    pub(crate) fn whatsapp_unread_page(
        &self,
        route: ComposeRoute,
        cursor: Option<unread::Cursor>,
    ) -> Result<Ticket<unread::Page>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_unread_page(route, cursor)
    }

    pub(crate) fn whatsapp_unread_original(
        &self,
        route: ComposeRoute,
        choice: unread::OriginalChoice,
    ) -> Result<Ticket<unread::Original>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_unread_original(route, choice)
    }

    pub(crate) fn whatsapp_shared_media(
        &self,
        route: ComposeRoute,
        filter: shelf::Filter,
        cursor: Option<shelf::Cursor>,
    ) -> Result<Ticket<shelf::Page>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_saved_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_shared_media(route, filter, cursor)
    }

    pub(crate) fn whatsapp_shared_links(
        &self,
        route: ComposeRoute,
        cursor: Option<link_previews::ShelfCursor>,
    ) -> Result<Ticket<link_previews::ShelfPage>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_shared_links(route, cursor)
    }

    pub(crate) fn whatsapp_shared_media_original(
        &self,
        route: ComposeRoute,
        choice: shelf::OriginalChoice,
    ) -> Result<Ticket<shelf::Original>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_saved_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_shared_media_original(route, choice)
    }

    pub(crate) fn read_whatsapp_link_preview(
        &self,
        route: ComposeRoute,
        message: u64,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::link_previews::Preview>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if !self.is_workspace()
            || self.broken
            || self.whatsapp_compose_route(chat) != Some(route)
            || !self.has_saved_link_preview(message)
        {
            return Err(StoreError::MissingReference.into());
        }
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app.read_whatsapp_link_preview(route, message)
    }

    pub(crate) fn read_whatsapp_location(
        &self,
        route: ComposeRoute,
        message: u64,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::locations::Coordinates>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(route) || !self.is_linked_location(message) {
            return Err(StoreError::MissingReference.into());
        }
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app.read_whatsapp_location(route, message)
    }

    pub(crate) fn linked_media_reference(
        &self,
        account: Scope,
        chat: u64,
        message: u64,
    ) -> Result<Ticket<LinkedMediaReference>, Error> {
        if !self.is_workspace() || self.broken || self.whatsapp_chat_scope(chat) != Some(account) {
            return Err(StoreError::MissingReference.into());
        }
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app.linked_media_reference(account, chat, message)
    }

    pub(crate) fn ingest_whatsapp_contacts(
        &self,
        scope: Scope,
        rows: Vec<crate::whatsapp_link::wire::Contact>,
    ) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.update_whatsapp_contacts(
            scope,
            rows.into_iter()
                .map(|r| ContactChange {
                    peer: r.peer,
                    version_ms: r.version_ms,
                    saved: r.saved.map(|p| SavedContact {
                        label: p.label,
                        ending: p.ending,
                        route: p.route,
                    }),
                })
                .collect(),
        )
    }

    pub(crate) fn mark_whatsapp_contacts_incomplete(
        &self,
        scope: Scope,
    ) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.mark_whatsapp_contacts_incomplete(scope)
    }

    pub(crate) fn whatsapp_blocked_contact_names(
        &self,
        scope: Scope,
        peers: Vec<Scope>,
    ) -> Result<Ticket<Vec<String>>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_blocked_contact_names(scope, peers)
    }

    pub(crate) fn whatsapp_directory(
        &self,
        scope: Scope,
    ) -> Result<Ticket<LinkedDirectory>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_directory(scope)
    }

    pub(crate) fn review_group_create(
        &self,
        scope: Scope,
        selected: Vec<wasabi_backend::whatsapp_text::group_create::MemberSelection>,
    ) -> Result<Ticket<Vec<wasabi_backend::whatsapp_text::group_create::MemberRoute>>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.review_group_create(scope, selected)
    }

    pub(crate) fn save_created_whatsapp_group(
        &self,
        scope: Scope,
        group: wasabi_backend::whatsapp_text::group_create::CreatedGroup,
    ) -> Result<Ticket<LinkedChat>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.save_created_whatsapp_group(scope, group)
    }

    pub(crate) fn open_looked_up_direct(
        &self,
        scope: Scope,
        verified: wasabi_backend::whatsapp_text::contacts::LookedUpDirect,
    ) -> Result<Ticket<LinkedChat>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.open_looked_up_direct(scope, verified)
    }

    pub(crate) fn open_whatsapp_self_chat(
        &self,
        scope: Scope,
        capsule: Vec<u8>,
    ) -> Result<Ticket<LinkedChat>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.open_whatsapp_self_chat(scope, capsule)
    }

    pub(crate) fn open_whatsapp_contact(
        &self,
        scope: Scope,
        choice: ContactChoice,
    ) -> Result<Ticket<LinkedChat>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.open_whatsapp_contact(scope, choice)
    }

    pub(crate) fn attach_opened_whatsapp_contact(
        &mut self,
        model: &mut Model,
        chat: LinkedChat,
    ) -> u64 {
        let id = chat.conversation as u64;
        self.attach_whatsapp_chat(model, chat);
        id
    }

    pub(crate) fn reviewed_group_route(
        &self,
        chat: u64,
        scope: Scope,
        peer: Scope,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::group_details::Target>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || self.whatsapp_chat_route(chat)
                != Some(LinkedRoute {
                    account: scope,
                    peer,
                    group: true,
                })
        {
            return Err(StoreError::MissingReference.into());
        }
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        self.app.whatsapp_group_details_target(scope, chat, peer)
    }

    pub(crate) fn known_group_names(
        &self,
        chat: u64,
        scope: Scope,
        peer: Scope,
        keys: Vec<Option<Scope>>,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::group_details::KnownRoster>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || self.whatsapp_chat_route(chat)
                != Some(LinkedRoute {
                    account: scope,
                    peer,
                    group: true,
                })
        {
            return Err(StoreError::MissingReference.into());
        }
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        self.app
            .whatsapp_group_details_names(scope, chat, peer, keys)
    }

    pub(crate) fn authorize_whatsapp_group_member(
        &self,
        chat: u64,
        scope: Scope,
        peer: Scope,
        member: wasabi_backend::whatsapp_text::group_details::SavedMember,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::group_details::MemberTarget>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || self.whatsapp_chat_route(chat)
                != Some(LinkedRoute {
                    account: scope,
                    peer,
                    group: true,
                })
        {
            return Err(StoreError::MissingReference.into());
        }
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        self.app
            .authorize_whatsapp_group_member(scope, chat, peer, member)
    }

    pub(crate) fn whatsapp_chat_scope(&self, chat: u64) -> Option<Scope> {
        self.whatsapp_chat_route(chat).map(|route| route.account)
    }

    pub(crate) fn whatsapp_chat_route(&self, chat: u64) -> Option<LinkedRoute> {
        self.whatsapp_chats.get(&chat).copied()
    }

    pub(crate) fn known_direct_call_chat(&self, account: Scope, peer: Scope) -> Option<u64> {
        if !self.is_workspace() || self.broken || account == peer {
            return None;
        }
        let mut exact = self.whatsapp_chats.iter().filter_map(|(chat, route)| {
            (route.account == account
                && route.peer == peer
                && !route.group
                && !self.archived_locally(*chat))
            .then_some(*chat)
        });
        let chat = exact.next()?;
        exact.next().is_none().then_some(chat)
    }

    pub(crate) fn is_whatsapp_self_chat(&self, chat: u64) -> bool {
        self.whatsapp_chat_route(chat)
            .is_some_and(|route| !route.group && route.account == route.peer)
    }

    pub(crate) fn review_whatsapp_quote(
        &self,
        account: Scope,
        chat: u64,
        message: u64,
    ) -> Result<Ticket<QuoteReview>, Error> {
        if !self.is_workspace() || self.broken || self.archived_locally(chat) {
            return Err(StoreError::MissingReference.into());
        }
        let route = self
            .whatsapp_chat_route(chat)
            .filter(|route| route.account == account)
            .ok_or(StoreError::MissingReference)?;
        let chat = i64::try_from(chat).map_err(|_| StoreError::MissingReference)?;
        let message = i64::try_from(message).map_err(|_| StoreError::MissingReference)?;
        self.app
            .review_whatsapp_quote(account, chat, message, route.group)
    }

    pub(crate) fn whatsapp_compose_route(&self, chat: u64) -> Option<ComposeRoute> {
        self.whatsapp_saved_route(chat)
            .filter(|_| !self.archived_locally(chat))
    }

    pub(crate) fn whatsapp_saved_group_mentions(
        &self,
        route: ComposeRoute,
    ) -> Result<Ticket<Vec<wasabi_backend::whatsapp_text::group_mentions::SavedMention>>, Error>
    {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if !route.group || self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_saved_group_mentions(route)
    }

    pub(crate) fn whatsapp_saved_group_mention_context(
        &self,
        route: ComposeRoute,
        choice: wasabi_backend::whatsapp_text::group_mentions::Choice,
    ) -> Result<Ticket<Vec<wasabi_backend::whatsapp_text::group_mentions::ContextRow>>, Error> {
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if !route.group || self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_saved_group_mention_context(route, choice)
    }

    pub(crate) fn whatsapp_saved_route(&self, chat: u64) -> Option<ComposeRoute> {
        if !self.is_workspace() || self.broken {
            return None;
        }
        let route = self.whatsapp_chat_route(chat)?;
        Some(ComposeRoute {
            conversation: i64::try_from(chat).ok()?,
            account: route.account,
            peer: route.peer,
            group: route.group,
        })
    }

    pub(super) fn restore_whatsapp_chat(&self, model: &mut Model) {
        if let Ok(Some(route)) = self.app.whatsapp_recent_chat().and_then(Ticket::wait)
            && let Ok(chat) = u64::try_from(route.conversation)
            && self.whatsapp_compose_route(chat) == Some(route)
            && model.chats.iter().any(|candidate| candidate.id == chat)
        {
            // Restore local selection only, not explicit opening/focus,
            // search text, acknowledgements, or the connection.
            model.active = chat;
        }
    }

    pub(crate) fn remember_whatsapp_chat(
        &mut self,
        ctx: &eframe::egui::Context,
        opened: Option<u64>,
    ) {
        if !self.is_workspace() || self.broken {
            return;
        }
        if let Some(chat) = opened {
            self.whatsapp_recent_write = Some(self.whatsapp_compose_route(chat));
        }
        if let Some(route) = self.whatsapp_recent_write {
            match self.app.remember_whatsapp_chat(route) {
                // Accepted local preference changes are ordered with scope
                // reads by the existing SQLite worker. No send is involved.
                Ok(_) => self.whatsapp_recent_write = None,
                Err(Error::QueueFull) => ctx.request_repaint_after(Duration::from_millis(45)),
                Err(_) => self.whatsapp_recent_write = None,
            }
        }
    }

    /// Forget only the owned Workspace's startup-selection pointer.
    pub(crate) fn forget_whatsapp_startup_chat(&mut self) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        let ticket = self.app.remember_whatsapp_chat(None)?;
        // Accepted older writes are ordered before this clear. Do not retry
        // an older unadmitted write after the explicit clear was accepted.
        self.whatsapp_recent_write = None;
        Ok(ticket)
    }

    pub(crate) fn has_saved_whatsapp_draft(&self, chat: u64) -> bool {
        let badges = &self.whatsapp_draft_badges;
        !badges.dirty.get()
            && badges.pending.is_none()
            && self.archive_contains(chat, false)
            && self
                .whatsapp_saved_route(chat)
                .is_some_and(|route| badges.known.get(&route.conversation) == Some(&route))
    }

    pub(crate) fn poll_whatsapp_draft_badges(&mut self, ctx: &eframe::egui::Context) {
        if !self.is_workspace() || self.broken || self.whatsapp_chats.is_empty() {
            return;
        }
        let badges = &mut self.whatsapp_draft_badges;
        if let Some(ticket) = &badges.pending {
            let Some(result) = ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(40));
                return;
            };
            badges.pending = None;
            // A newer admitted save, discard or draft consumption ordered
            // behind this read requires a fresh FIFO snapshot.
            if !badges.dirty.get() {
                badges.known = result
                    .unwrap_or_default()
                    .into_iter()
                    .map(|route| (route.conversation, route))
                    .collect();
                ctx.request_repaint();
                return;
            }
        }
        if badges.dirty.get() {
            badges.known.clear();
            match self.app.whatsapp_draft_presence() {
                Ok(ticket) => {
                    badges.dirty.set(false);
                    badges.pending = Some(ticket);
                    ctx.request_repaint_after(Duration::from_millis(40));
                }
                Err(Error::QueueFull) => ctx.request_repaint_after(Duration::from_millis(75)),
                Err(_) => badges.dirty.set(false),
            }
        }
    }

    pub(crate) fn read_whatsapp_compose(
        &self,
        route: ComposeRoute,
    ) -> Result<Ticket<ComposeDraft>, Error> {
        if self.whatsapp_compose_route(route.conversation as u64) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_compose_draft(route)
    }

    pub(crate) fn save_whatsapp_compose(
        &self,
        draft: ComposeVersion,
        body: &str,
        quote: Option<QuoteChoice>,
    ) -> Result<Ticket<ComposeVersion>, Error> {
        let route = draft.route();
        if self.whatsapp_compose_route(route.conversation as u64) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        let ticket = self.app.save_whatsapp_compose(draft, body, quote)?;
        self.whatsapp_draft_badges.dirty.set(true);
        Ok(ticket)
    }

    pub(super) fn restore_linked_unsent_draft(
        &self,
        reviewed: wasabi_backend::whatsapp_text::send_review::restore::Reviewed,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::send_review::restore::Outcome>, Error> {
        let route = reviewed.route();
        let chat = u64::try_from(route.conversation).map_err(|_| StoreError::MissingReference)?;
        if self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        let ticket = self.app.restore_never_dispatched(reviewed)?;
        // As with an ordinary save, refresh only presence after the admitted
        // SQLite command. Do not open the composer or change timeline state.
        self.whatsapp_draft_badges.dirty.set(true);
        Ok(ticket)
    }

    pub(crate) fn authorize_whatsapp_text(
        &self,
        draft: ComposeVersion,
        attempt: Attempt,
        body: String,
        quote: Option<QuoteChoice>,
        target: SendTarget,
    ) -> Result<Ticket<AuthorizedText>, Error> {
        let route = draft.route();
        if self.whatsapp_compose_route(route.conversation as u64) != Some(route)
            || target.peer != route.peer
            || target.group != route.group
        {
            return Err(StoreError::MissingReference.into());
        }
        let created_ms = super::now_millis().ok_or(StoreError::Invalid("local clock"))?;
        let ticket = self.app.authorize_whatsapp_text(AuthorizeText {
            account: route.account,
            conversation: route.conversation,
            target,
            attempt,
            body,
            created_ms,
            quote,
            draft,
        })?;
        self.whatsapp_draft_badges.dirty.set(true);
        Ok(ticket)
    }

    pub(crate) fn bind_whatsapp_receipt(
        &self,
        chat: u64,
        scope: Scope,
        attempt: Attempt,
        peer: Scope,
        key: Scope,
        capsule: Vec<u8>,
    ) -> Result<Ticket<()>, Error> {
        if !self.is_workspace()
            || self.broken
            || !self
                .whatsapp_chat_route(chat)
                .is_some_and(|route| route.account == scope && route.peer == peer)
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app
            .bind_whatsapp_receipt(scope, chat as i64, attempt, peer, key, capsule)
    }

    pub(crate) fn can_view_recent_contact_card(
        &self,
        chat: u64,
        route: ComposeRoute,
        key: Scope,
    ) -> Result<Ticket<()>, Error> {
        if route.group || self.whatsapp_compose_route(chat) != Some(route) {
            return Err(StoreError::MissingReference.into());
        }
        self.app.can_view_recent_contact_card(route, key)
    }

    pub(crate) fn review_direct_poll_vote(
        &self,
        scope: Scope,
        peer: Scope,
        chat: u64,
        message: u64,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::polls::VoteReview>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || !self
                .whatsapp_chat_route(chat)
                .is_some_and(|route| route.account == scope && route.peer == peer && !route.group)
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.review_direct_poll_vote(
            scope,
            peer,
            i64::try_from(chat).map_err(|_| StoreError::MissingReference)?,
            i64::try_from(message).map_err(|_| StoreError::MissingReference)?,
        )
    }

    pub(crate) fn review_group_poll_vote(
        &self,
        scope: Scope,
        peer: Scope,
        chat: u64,
        message: u64,
        title: &str,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::polls::VoteReview>, Error> {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || self.whatsapp_chat_route(chat)
                != Some(LinkedRoute {
                    account: scope,
                    peer,
                    group: true,
                })
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.review_group_poll_vote(
            scope,
            i64::try_from(chat).map_err(|_| StoreError::MissingReference)?,
            i64::try_from(message).map_err(|_| StoreError::MissingReference)?,
            SendTarget {
                peer,
                group: true,
                label: title.to_owned(),
            },
        )
    }

    pub(crate) fn whatsapp_reviewed_direct_destination(
        &self,
        chat: u64,
        scope: Scope,
        target: SendTarget,
    ) -> Result<Ticket<Vec<u8>>, Error> {
        if !self.is_workspace()
            || self.broken
            || !self.whatsapp_chat_route(chat).is_some_and(|route| {
                route.account == scope && !route.group && route.peer == target.peer
            })
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_reviewed_direct_destination(
            scope,
            i64::try_from(chat).map_err(|_| StoreError::MissingReference)?,
            target,
        )
    }

    pub(crate) fn review_group_destination(
        &self,
        chat: u64,
        scope: Scope,
        target: SendTarget,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::group_details::ReviewedGroupDestination>, Error>
    {
        if !self.is_workspace()
            || self.broken
            || self.archived_locally(chat)
            || !target.group
            || self.whatsapp_chat_route(chat)
                != Some(LinkedRoute {
                    account: scope,
                    peer: target.peer,
                    group: true,
                })
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.review_group_destination(
            scope,
            i64::try_from(chat).map_err(|_| StoreError::MissingReference)?,
            target,
        )
    }

    pub(crate) fn whatsapp_block_contact(
        &self,
        scope: Scope,
        choice: wasabi_backend::whatsapp_text::contacts::BlockContactChoice,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::contacts::BlockContactTarget>, Error> {
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_block_contact(scope, choice)
    }

    pub(crate) fn whatsapp_group_receipt_target(
        &self,
        chat: u64,
        scope: Scope,
        message: u64,
    ) -> Result<Ticket<wasabi_backend::whatsapp_text::receipts::GroupReceiptTarget>, Error> {
        if !self.is_workspace()
            || self.broken
            || !self
                .whatsapp_chat_route(chat)
                .is_some_and(|route| route.account == scope && route.group)
        {
            return Err(StoreError::MissingReference.into());
        }
        self.app.whatsapp_group_receipt_target(
            scope,
            i64::try_from(chat).map_err(|_| StoreError::MissingReference)?,
            i64::try_from(message).map_err(|_| StoreError::MissingReference)?,
        )
    }

    pub(crate) fn apply_whatsapp_receipts(
        &self,
        scope: Scope,
        rows: Vec<crate::whatsapp_link::wire::Receipt>,
    ) -> Result<Ticket<Vec<i64>>, Error> {
        use crate::whatsapp_link::wire::Evidence as Wire;
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.apply_whatsapp_receipts(
            scope,
            rows.into_iter()
                .map(|row| Receipt {
                    peer: row.peer,
                    message_key: row.key,
                    evidence: match row.evidence {
                        Wire::Sent => Evidence::Sent,
                        Wire::Delivered => Evidence::Delivered,
                        Wire::Read => Evidence::Read,
                        Wire::GroupAcknowledged => Evidence::GroupAcknowledged,
                    },
                })
                .collect(),
        )
    }

    pub(crate) fn settle_whatsapp_text(
        &self,
        chat: u64,
        account: Scope,
        attempt: Attempt,
        outcome: Submission,
    ) -> Result<Ticket<()>, Error> {
        if !self.is_workspace() || self.whatsapp_chat_scope(chat) != Some(account) {
            return Err(StoreError::MissingReference.into());
        }
        self.app
            .settle_whatsapp_text(account, chat as i64, attempt, outcome)
    }

    pub(crate) fn refresh_whatsapp_history(&mut self, id: u64) {
        self.controls.invalidate_incoming_summary(id);
        if let Some(chat) = self.chats.get_mut(&id) {
            // Nothing here selects, scrolls, clears a draft, or marks read.
            chat.read = None;
            chat.read_failed = false;
            chat.refresh = true;
        }
        self.search.invalidate_after_text_write(Instant::now());
    }

    pub(crate) fn refresh_whatsapp_reactions(&mut self, id: u64) {
        if let Some(chat) = self.chats.get_mut(&id) {
            chat.read = None;
            chat.read_failed = false;
            chat.refresh = true;
        }
    }

    pub(crate) fn hide_changing_group_mentions(&mut self, scope: Scope, events: &[wire::Mutation]) {
        let Some(chat) = self.group_mention_view else {
            return;
        };
        if self.whatsapp_chats.get(&chat).is_none_or(|route| {
            route.account != scope
                || !route.group
                || !events
                    .iter()
                    .any(|event| event.group && !event.own && event.peer == route.peer)
        }) {
            return;
        }
        self.group_mention_rows.clear();
        if let Some(state) = self.chats.get_mut(&chat) {
            // Drop any older page. The existing FIFO latest read only
            // after mutation admission can restore intact badges.
            state.read = None;
            state.refresh = true;
        }
    }

    pub(crate) fn project_whatsapp_lifecycle(&mut self, model: &mut Model, changes: Vec<Delta>) {
        if changes.is_empty() {
            return;
        }
        let mut chats = std::collections::BTreeSet::new();
        for delta in &changes {
            let chat = delta.chat as u64;
            self.link_preview_rows.remove(&(delta.message as u64));
            if self.group_mention_view == Some(chat) {
                self.group_mention_rows.remove(&(delta.message as u64));
            }
            chats.insert(chat);
            if let Some(current) = model.chats.iter_mut().find(|row| row.id == chat) {
                update_linked_rows(&mut current.messages, delta);
            }
            self.project_linked_history_change(delta);
        }
        for chat in chats {
            self.refresh_whatsapp_reactions(chat);
            self.refresh_linked_read_restore(chat);
        }
        self.search.invalidate_after_text_write(Instant::now());
    }

    pub(crate) fn project_whatsapp_changes(&mut self, model: &mut Model, rows: Vec<LinkedChat>) {
        if rows.is_empty() {
            return;
        }
        for row in rows {
            let id = row.conversation as u64;
            self.attach_whatsapp_chat(model, row);
            self.refresh_whatsapp_history(id);
        }
    }

    pub(crate) fn ingest_whatsapp_group_facts(
        &self,
        scope: Scope,
        rows: Vec<crate::whatsapp_link::wire::GroupChange>,
    ) -> Result<Ticket<Vec<LinkedChat>>, Error> {
        use crate::whatsapp_link::wire::GroupFact;
        if !self.is_workspace() || self.broken {
            return Err(StoreError::MissingReference.into());
        }
        self.app.update_whatsapp_groups(
            scope,
            rows.into_iter()
                .map(|r| GroupChange {
                    peer: r.peer,
                    at_ms: r.at_ms,
                    fact: match r.fact {
                        GroupFact::Subject(s) => Fact::Subject(s),
                        GroupFact::AdminPosting(b) => Fact::AdminPosting(b),
                        GroupFact::Disappearing(n) => Fact::Disappearing(n),
                    },
                })
                .collect(),
        )
    }

    pub(crate) fn project_whatsapp_group_facts(
        &mut self,
        model: &mut Model,
        rows: Vec<LinkedChat>,
    ) {
        for row in rows {
            self.attach_whatsapp_chat(model, row);
        }
    }

    fn attach_whatsapp_chat(&mut self, model: &mut Model, chat: LinkedChat) {
        let id = chat.conversation as u64;
        let group = chat.group.is_some();
        let own = !group && chat.scope == chat.peer;
        let route = LinkedRoute {
            account: chat.scope,
            peer: chat.peer,
            group,
        };
        if route.account == [0; 32] || route.peer == [0; 32] {
            return;
        }
        if let Some(existing_route) = self.whatsapp_chats.get(&id) {
            if *existing_route == route
                && route.group
                && let Some(facts) = chat.group
                && let Some(existing) = model.chats.iter_mut().find(|row| row.id == id)
            {
                existing.name = chat.label;
                existing.about = group_caption(&facts);
            }
            return;
        }
        if model.chats.iter().any(|row| row.id == id) {
            return;
        }
        self.whatsapp_chats.insert(id, route);
        model.chats.push(Chat {
            id,
            name: chat.label,
            initials: (if own {
                "You"
            } else if group {
                "WG"
            } else {
                "W"
            })
            .into(),
            about: if own {
                "WhatsApp · Your own account · Text only".to_owned()
            } else {
                chat.group
                    .as_ref()
                    .map_or_else(|| "WhatsApp · Direct text".to_owned(), group_caption)
            },
            group,
            unread: 0,
            pinned: false,
            muted: false,
            messages: Vec::new(),
            draft: String::new(),
            reply_to: None,
        });
        self.chats.entry(id).or_default().refresh = true;
        self.controls.track_discovered_direct(id);
        self.controls.mark_inbox_dirty();
    }
}

fn group_caption(group: &GroupFacts) -> String {
    let mut rows = vec!["WhatsApp group"];
    if group.admin_posting.is_some() || group.disappearing_secs.is_some() {
        rows.push("Last observed:");
    }
    if let Some(admin) = group.admin_posting {
        rows.push(if admin {
            "Admin-only posting"
        } else {
            "Admin-only posting off"
        });
    }
    if let Some(expiration) = group.disappearing_secs {
        rows.push(if expiration == 0 {
            "Disappearing off"
        } else {
            "Disappearing on"
        });
    }
    rows.join(" · ")
}

pub(super) fn update_linked_rows(rows: &mut [crate::model::Message], delta: &Delta) {
    let id = delta.message as u64;
    let replacement = match &delta.change {
        Change::Edited(text) => text.as_str(),
        Change::Revoked => lifecycle::REVOKED_MESSAGE,
        Change::RemovedForMe => lifecycle::REMOVED_FOR_ME_MESSAGE,
    };
    let revoked = matches!(delta.change, Change::Revoked | Change::RemovedForMe);
    let mut preview = None;
    for row in rows {
        if row.id == id {
            if row.revoked_on_whatsapp && !revoked {
                continue;
            }
            row.text = replacement.to_owned();
            row.linked_group_reply = false;
            row.edited_on_whatsapp = !revoked;
            row.revoked_on_whatsapp = revoked;
            if revoked {
                row.linked_poll = None;
                row.reply_to = None;
                row.linked_quote = None;
                row.linked_reactions = [0; 7];
            }
        } else if row.reply_to == Some(id) {
            let snippet =
                preview.get_or_insert_with(|| replacement.chars().take(180).collect::<String>());
            row.linked_quote = Some(snippet.clone());
        }
    }
}
