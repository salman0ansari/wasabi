use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::whatsapp_text::compose_drafts::{self, Route, Snapshot, Version};
use crate::whatsapp_text::contacts::{
    self, ContactChange, ContactChoice, LinkedDirectory, LookedUpDirect,
};
use crate::whatsapp_text::groups::{self, GroupChange};
use crate::whatsapp_text::inbox_settings as observed_inbox;
use crate::whatsapp_text::media::{LinkedMediaReference, shelf};
use crate::whatsapp_text::outgoing_reactions as outgoing;
use crate::whatsapp_text::own_forward as forwarding;
use crate::whatsapp_text::own_mutations as own;
use crate::whatsapp_text::reaction_details;
use crate::whatsapp_text::read_receipt as read;
use crate::whatsapp_text::receipts::{self, GroupReceiptTarget, Receipt};
use crate::whatsapp_text::relations::{QuoteChoice, QuoteReview, Reaction};
use crate::whatsapp_text::stars;
use crate::whatsapp_text::{find, group_mentions, notifications, send_review, unread};
use crate::whatsapp_text::{group_create, group_details};
use crate::whatsapp_text::{
    lifecycle::Event,
    link_previews::{self, Preview as LinkPreview, TimelinePage},
    locations::Coordinates,
};
use crate::{
    ConversationId, Store,
    whatsapp_text::{
        self, Attempt, AuthorizeText, AuthorizedText, LinkedChat, LinkedCommit, LinkedText, Scope,
        SendTarget, Submission,
    },
};

pub(super) struct SaveCompose {
    version: Version,
    body: String,
    quote: Option<QuoteChoice>,
}

pub(super) enum Request {
    Ingest(
        Scope,
        Vec<LinkedText>,
        Vec<Reaction>,
        Vec<Event>,
        Option<notifications::Window>,
        Reply<LinkedCommit>,
    ),
    Chats(Reply<Vec<LinkedChat>>),
    RecentChat(Reply<Option<Route>>),
    RememberChat(Option<Route>, Reply<()>),
    ComposeDraft(Route, Reply<Snapshot>),
    DraftPresence(Reply<Vec<Route>>),
    SaveComposeDraft(Box<SaveCompose>, Reply<Version>),
    MediaReference(Scope, ConversationId, i64, Reply<LinkedMediaReference>),
    SharedMedia(
        Box<(Route, shelf::Filter, Option<shelf::Cursor>)>,
        Reply<shelf::Page>,
    ),
    SharedMediaOriginal(Box<(Route, shelf::OriginalChoice)>, Reply<shelf::Original>),
    SharedLinks(
        Box<(Route, Option<link_previews::ShelfCursor>)>,
        Reply<link_previews::ShelfPage>,
    ),
    ReadLocation(Route, i64, Reply<Coordinates>),
    TimelineWithPreviews(Route, usize, bool, Reply<TimelinePage>),
    ReadLinkPreview(Route, i64, Reply<LinkPreview>),
    RecentContactCard(Route, Scope, Reply<()>),
    UnreadPage(Box<(Route, Option<unread::Cursor>)>, Reply<unread::Page>),
    UnreadOriginal(
        Box<(Route, unread::OriginalChoice)>,
        Reply<unread::Original>,
    ),
    SendReview(
        Box<(Route, send_review::Filter, Option<send_review::Cursor>)>,
        Reply<send_review::Page>,
    ),
    ReviewNeverDispatched(
        Box<send_review::restore::Candidate>,
        Reply<send_review::restore::Review>,
    ),
    RestoreNeverDispatched(
        Box<send_review::restore::Reviewed>,
        Reply<send_review::restore::Outcome>,
    ),
    FindPage(
        Box<(Route, String, Option<find::Cursor>)>,
        Reply<find::Page>,
    ),
    FindContext(Box<(Route, String, i64)>, Reply<crate::MessageContext>),
    GroupSenderPage(Box<(Route, i64, Option<find::Cursor>)>, Reply<find::Page>),
    GroupSenderContext(Box<(Route, i64, i64)>, Reply<crate::MessageContext>),
    SavedGroupMentions(Route, Reply<Vec<group_mentions::SavedMention>>),
    SavedGroupMentionContext(
        Box<(Route, group_mentions::Choice)>,
        Reply<Vec<group_mentions::ContextRow>>,
    ),
    DateContext(Route, find::UtcDay, Reply<Option<crate::MessageContext>>),
    QuoteContext(Box<(Route, i64, i64)>, Reply<crate::MessageContext>),
    QuoteReview(Scope, ConversationId, i64, bool, Reply<QuoteReview>),
    GroupReceiptTarget(Scope, ConversationId, i64, Reply<GroupReceiptTarget>),
    ReactionDetailsLookup(Route, i64, bool, Reply<reaction_details::Lookup>),
    ReactionDetails(
        Box<(reaction_details::Lookup, reaction_details::ActorMatches)>,
        Reply<reaction_details::Details>,
    ),
    ReviewedDirectRoute(Scope, ConversationId, SendTarget, Reply<Vec<u8>>),
    ReviewOwnForward(Route, i64, Reply<forwarding::Review>),
    AuthorizeOwnPrivateRemoval(
        Box<forwarding::Source>,
        Reply<forwarding::AuthorizedPrivateRemoval>,
    ),
    AuthorizeOwnForward(
        Box<(forwarding::Source, ConversationId, SendTarget)>,
        Reply<forwarding::Authorized>,
    ),
    AuthorizeOwnGroupForward(
        Box<(forwarding::Source, ConversationId, SendTarget)>,
        Reply<forwarding::Authorized>,
    ),
    ReviewedGroupDestination(
        Scope,
        ConversationId,
        SendTarget,
        Reply<whatsapp_text::group_details::ReviewedGroupDestination>,
    ),
    ReviewDirectPollVote(
        Scope,
        Scope,
        ConversationId,
        i64,
        Reply<whatsapp_text::polls::VoteReview>,
    ),
    ReviewGroupPollVote(
        Scope,
        ConversationId,
        i64,
        SendTarget,
        Reply<whatsapp_text::polls::VoteReview>,
    ),
    BlockContact(
        Scope,
        contacts::BlockContactChoice,
        Reply<contacts::BlockContactTarget>,
    ),
    BindReceipt(
        Scope,
        ConversationId,
        Attempt,
        Scope,
        Scope,
        Vec<u8>,
        Reply<()>,
    ),
    ReviewOwn(Scope, ConversationId, i64, own::Kind, Reply<own::Review>),
    AuthorizeOwn(
        Scope,
        ConversationId,
        own::Choice,
        own::Action,
        Reply<own::Authorized>,
    ),
    Receipts(Scope, Vec<Receipt>, Reply<Vec<ConversationId>>),

    Stars(Scope, Vec<stars::Observation>, Reply<u64>),
    StarGap(Scope, Reply<()>),
    ReviewStar(Scope, ConversationId, i64, Reply<stars::StarReview>),
    ReviewReadReceipt(Scope, Scope, ConversationId, i64, Reply<read::Review>),
    AuthorizeReadReceipt(
        Scope,
        Scope,
        ConversationId,
        read::Choice,
        Reply<read::Authorized>,
    ),
    ReviewMessageAction(
        Scope,
        ConversationId,
        i64,
        bool,
        Option<Scope>,
        Reply<outgoing::MessageReview>,
    ),
    AuthorizeMessageAction(
        Scope,
        ConversationId,
        outgoing::MessageChoice,
        outgoing::MessageAction,
        Reply<outgoing::AuthorizedMessageAction>,
    ),
    AuthorizeStar(
        Scope,
        ConversationId,
        stars::StarChoice,
        bool,
        Reply<stars::AuthorizedStar>,
    ),
    ObserveInbox(Scope, Vec<observed_inbox::Observation>, Reply<()>),
    InboxGap(Scope, Reply<()>),
    AuthorizeSetting(
        Scope,
        ConversationId,
        observed_inbox::SettingChoice,
        String,
        observed_inbox::Setting,
        Reply<observed_inbox::AuthorizedSetting>,
    ),
    ObservedInbox(
        Scope,
        observed_inbox::Filter,
        Option<observed_inbox::Cursor>,
        bool,
        Reply<observed_inbox::Page>,
    ),
    StarPage(
        Scope,
        ConversationId,
        Option<stars::Cursor>,
        Reply<stars::Page>,
    ),
    ViewStar(
        Scope,
        ConversationId,
        stars::Choice,
        Reply<crate::MessageContext>,
    ),
    AccountStarPage(
        Scope,
        Option<stars::account::Cursor>,
        Reply<stars::account::Page>,
    ),
    AccountStarView(Scope, stars::account::Choice, Reply<stars::account::View>),
    GroupFacts(Scope, Vec<GroupChange>, Reply<Vec<LinkedChat>>),
    GroupDetailsTarget(Scope, ConversationId, Scope, Reply<group_details::Target>),
    GroupDetailsNames(
        Scope,
        ConversationId,
        Scope,
        Vec<Option<Scope>>,
        Reply<group_details::KnownRoster>,
    ),
    AuthorizeGroupMember(
        Scope,
        ConversationId,
        Scope,
        group_details::SavedMember,
        Reply<group_details::MemberTarget>,
    ),
    ContactChanges(Scope, Vec<ContactChange>, Reply<()>),
    ContactGap(Scope, Reply<()>),
    Directory(Scope, Reply<LinkedDirectory>),
    BlockedContactNames(Scope, Vec<Scope>, Reply<Vec<String>>),
    OpenLookedUpDirect(Scope, LookedUpDirect, Reply<LinkedChat>),
    OpenSelfChat(Scope, Vec<u8>, Reply<LinkedChat>),
    ReviewGroupCreate(
        Scope,
        Vec<group_create::MemberSelection>,
        Reply<Vec<group_create::MemberRoute>>,
    ),
    SaveCreatedGroup(Scope, group_create::CreatedGroup, Reply<LinkedChat>),
    OpenContact(Scope, ContactChoice, Reply<LinkedChat>),
    Authorize(Box<AuthorizeText>, Reply<AuthorizedText>),
    Settle(Scope, ConversationId, Attempt, Submission, Reply<()>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Ingest(account, rows, reactions, events, notices, reply) => {
                let _ = reply
                    .send(store.ingest_whatsapp_text(account, rows, reactions, events, notices));
            }
            Self::RecentChat(reply) => {
                let _ = reply.send(store.whatsapp_recent_chat());
            }
            Self::RememberChat(route, reply) => {
                let _ = reply.send(store.remember_whatsapp_chat(route));
            }
            Self::DraftPresence(reply) => {
                let _ = reply.send(store.whatsapp_draft_presence());
            }
            Self::ComposeDraft(route, reply) => {
                let _ = reply.send(store.whatsapp_compose_draft(route));
            }
            Self::SaveComposeDraft(save, reply) => {
                let _ =
                    reply.send(store.save_whatsapp_compose(save.version, &save.body, save.quote));
            }
            Self::Authorize(send, reply) => {
                let _ = reply.send(store.authorize_whatsapp_text(*send));
            }
            Self::Settle(account, chat, attempt, outcome, reply) => {
                let _ = reply.send(store.settle_whatsapp_text(account, chat, attempt, outcome));
            }
            Self::ContactChanges(scope, rows, reply) => {
                let _ = reply.send(store.update_whatsapp_contacts(scope, rows));
            }
            Self::ContactGap(scope, reply) => {
                let _ = reply.send(store.mark_whatsapp_contacts_incomplete(scope));
            }
            Self::Directory(scope, reply) => {
                let _ = reply.send(store.whatsapp_directory(scope));
            }
            Self::BlockedContactNames(scope, peers, reply) => {
                let _ = reply.send(store.whatsapp_blocked_contact_names(scope, &peers));
            }
            Self::ReviewGroupCreate(scope, selected, reply) => {
                let _ = reply.send(store.review_group_create(scope, selected));
            }
            Self::SaveCreatedGroup(scope, group, reply) => {
                let _ = reply.send(store.save_created_whatsapp_group(scope, group));
            }
            Self::OpenLookedUpDirect(scope, verified, reply) => {
                let _ = reply.send(store.open_looked_up_direct(scope, verified));
            }
            Self::OpenSelfChat(scope, capsule, reply) => {
                let _ = reply.send(store.open_whatsapp_self_chat(scope, capsule));
            }
            Self::OpenContact(scope, contact, reply) => {
                let _ = reply.send(store.open_whatsapp_contact(scope, contact));
            }
            Self::Stars(scope, observations, reply) => {
                let _ = reply.send(store.store_whatsapp_stars(scope, observations));
            }
            Self::StarGap(scope, reply) => {
                let _ = reply.send(store.mark_whatsapp_star_gap(scope));
            }
            Self::ReviewReadReceipt(scope, peer, chat, message, reply) => {
                let _ = reply.send(store.review_whatsapp_read_receipt(scope, peer, chat, message));
            }
            Self::AuthorizeReadReceipt(scope, peer, chat, choice, reply) => {
                let _ =
                    reply.send(store.authorize_whatsapp_read_receipt(scope, peer, chat, choice));
            }
            Self::ReactionDetailsLookup(route, message, include_names, reply) => {
                let _ = reply.send(store.whatsapp_reaction_details_lookup(
                    route,
                    message,
                    include_names,
                ));
            }
            Self::ReactionDetails(data, reply) => {
                let (lookup, matches) = *data;
                let _ = reply.send(store.whatsapp_reaction_details(lookup, matches));
            }
            Self::ReviewMessageAction(scope, chat, message, group, reactor, reply) => {
                let _ = reply.send(
                    store.review_whatsapp_message_action(scope, chat, message, group, reactor),
                );
            }
            Self::AuthorizeMessageAction(scope, chat, choice, action, reply) => {
                let _ = reply
                    .send(store.authorize_whatsapp_message_action(scope, chat, choice, action));
            }
            Self::ReviewStar(scope, chat, message, reply) => {
                let _ = reply.send(store.review_whatsapp_star(scope, chat, message));
            }
            Self::AuthorizeStar(scope, chat, choice, starred, reply) => {
                let _ = reply.send(store.authorize_whatsapp_star(scope, chat, choice, starred));
            }
            Self::ObserveInbox(scope, rows, reply) => {
                let _ = reply.send(store.store_whatsapp_inbox_settings(scope, rows));
            }
            Self::InboxGap(scope, reply) => {
                let _ = reply.send(store.mark_whatsapp_inbox_gap(scope));
            }
            Self::AuthorizeSetting(scope, chat, choice, title, setting, reply) => {
                let _ = reply
                    .send(store.authorize_whatsapp_setting(scope, chat, choice, &title, setting));
            }
            Self::ObservedInbox(scope, filter, before, mask, reply) => {
                let _ = reply.send(store.whatsapp_inbox_settings(scope, filter, before, mask));
            }
            Self::StarPage(scope, chat, before, reply) => {
                let _ = reply.send(store.whatsapp_stars(scope, chat, before));
            }
            Self::ViewStar(scope, chat, choice, reply) => {
                let _ = reply.send(store.view_whatsapp_star(scope, chat, choice));
            }
            Self::AccountStarPage(scope, before, reply) => {
                let _ = reply.send(store.whatsapp_account_stars(scope, before));
            }
            Self::AccountStarView(scope, choice, reply) => {
                let _ = reply.send(store.view_whatsapp_account_star(scope, choice));
            }
            Self::GroupDetailsTarget(scope, chat, peer, reply) => {
                let _ = reply.send(store.whatsapp_group_details_target(scope, chat, peer));
            }
            Self::GroupDetailsNames(scope, chat, peer, rows, reply) => {
                let _ = reply.send(store.whatsapp_group_details_names(scope, chat, peer, rows));
            }
            Self::AuthorizeGroupMember(scope, chat, peer, member, reply) => {
                let _ =
                    reply.send(store.authorize_whatsapp_group_member(scope, chat, peer, member));
            }
            Self::GroupFacts(scope, rows, reply) => {
                let _ = reply.send(store.update_whatsapp_groups(scope, rows));
            }
            Self::ReviewDirectPollVote(scope, peer, chat, message, reply) => {
                let _ = reply.send(store.review_direct_poll_vote(scope, peer, chat, message));
            }
            Self::ReviewGroupPollVote(scope, chat, message, target, reply) => {
                let _ = reply.send(store.review_group_poll_vote(scope, chat, message, target));
            }
            Self::ReviewedDirectRoute(scope, chat, target, reply) => {
                let _ = reply.send(store.whatsapp_reviewed_direct_destination(scope, chat, target));
            }
            Self::ReviewOwnForward(route, message, reply) => {
                let _ = reply.send(store.review_own_forward(route, message));
            }
            Self::AuthorizeOwnPrivateRemoval(source, reply) => {
                let _ = reply.send(store.authorize_own_private_removal(*source));
            }
            Self::AuthorizeOwnForward(request, reply) => {
                let (source, destination, target) = *request;
                let _ = reply.send(store.authorize_own_forward(source, destination, target));
            }
            Self::AuthorizeOwnGroupForward(request, reply) => {
                let (source, destination, target) = *request;
                let _ = reply.send(store.authorize_own_group_forward(source, destination, target));
            }
            Self::ReviewedGroupDestination(scope, chat, target, reply) => {
                let _ = reply.send(store.review_group_destination(scope, chat, target));
            }
            Self::BlockContact(scope, choice, reply) => {
                let _ = reply.send(store.whatsapp_block_contact(scope, choice));
            }
            Self::GroupReceiptTarget(scope, chat, message, reply) => {
                let _ = reply.send(store.whatsapp_group_receipt_target(scope, chat, message));
            }
            Self::BindReceipt(scope, chat, attempt, peer, key, capsule, reply) => {
                let _ = reply
                    .send(store.bind_whatsapp_receipt(scope, chat, attempt, peer, key, capsule));
            }
            Self::ReviewOwn(scope, chat, message, kind, reply) => {
                let _ = reply.send(store.review_whatsapp_own(scope, chat, message, kind));
            }
            Self::AuthorizeOwn(scope, chat, choice, action, reply) => {
                let _ = reply.send(store.authorize_whatsapp_own(scope, chat, choice, action));
            }
            Self::Receipts(scope, rows, reply) => {
                let _ = reply.send(store.apply_whatsapp_receipts(scope, rows));
            }
            Self::QuoteReview(scope, chat, message, group, reply) => {
                let _ = reply.send(store.review_whatsapp_quote(scope, chat, message, group));
            }
            Self::MediaReference(scope, chat, message, reply) => {
                let _ = reply.send(store.linked_media_reference(scope, chat, message));
            }
            Self::FindPage(request, reply) => {
                let (route, query, cursor) = *request;
                let _ = reply.send(store.whatsapp_find_page(route, &query, cursor));
            }
            Self::GroupSenderPage(request, reply) => {
                let (route, source, cursor) = *request;
                let _ = reply.send(store.whatsapp_group_sender_page(route, source, cursor));
            }
            Self::GroupSenderContext(request, reply) => {
                let (route, source, target) = *request;
                let _ = reply.send(store.whatsapp_group_sender_context(route, source, target));
            }
            Self::SavedGroupMentions(route, reply) => {
                let _ = reply.send(store.whatsapp_saved_group_mentions(route));
            }
            Self::SavedGroupMentionContext(request, reply) => {
                let (route, choice) = *request;
                let _ = reply.send(store.whatsapp_saved_group_mention_context(route, choice));
            }
            Self::DateContext(route, day, reply) => {
                let _ = reply.send(store.whatsapp_date_context(route, day));
            }
            Self::FindContext(request, reply) => {
                let (route, query, message) = *request;
                let _ = reply.send(store.whatsapp_find_context(route, &query, message));
            }
            Self::QuoteContext(query, reply) => {
                let (route, source, target) = *query;
                let _ = reply.send(store.whatsapp_quote_context(route, source, target));
            }
            Self::SendReview(query, reply) => {
                let (route, filter, cursor) = *query;
                let _ = reply.send(store.whatsapp_send_review(route, filter, cursor));
            }
            Self::ReviewNeverDispatched(source, reply) => {
                let _ = reply.send(store.review_never_dispatched(*source));
            }
            Self::RestoreNeverDispatched(reviewed, reply) => {
                let _ = reply.send(store.restore_never_dispatched(*reviewed));
            }
            Self::UnreadPage(query, reply) => {
                let (route, cursor) = *query;
                let _ = reply.send(store.whatsapp_unread_page(route, cursor));
            }
            Self::UnreadOriginal(request, reply) => {
                let (route, choice) = *request;
                let _ = reply.send(store.whatsapp_unread_original(route, choice));
            }
            Self::SharedMedia(scope, reply) => {
                let (route, filter, cursor) = *scope;
                let _ = reply.send(store.whatsapp_shared_media(route, filter, cursor));
            }
            Self::SharedLinks(request, reply) => {
                let (route, cursor) = *request;
                let _ = reply.send(store.whatsapp_shared_links(route, cursor));
            }
            Self::SharedMediaOriginal(request, reply) => {
                let (route, choice) = *request;
                let _ = reply.send(store.whatsapp_shared_media_original(route, choice));
            }
            Self::RecentContactCard(route, key, reply) => {
                let _ = reply.send(store.can_view_recent_contact_card(route, key));
            }
            Self::TimelineWithPreviews(route, limit, mentions, reply) => {
                let _ = reply.send(store.whatsapp_page_with_previews(route, limit, mentions));
            }
            Self::ReadLinkPreview(route, message, reply) => {
                let _ = reply.send(store.whatsapp_link_preview(route, message));
            }
            Self::ReadLocation(route, message, reply) => {
                let _ = reply.send(store.whatsapp_location(route, message));
            }
            Self::Chats(reply) => {
                let _ = reply.send(store.linked_whatsapp_chats());
            }
        }
    }
}

impl LocalApplication {
    pub fn ingest_whatsapp_text(
        &self,
        account: Scope,
        rows: Vec<LinkedText>,
        reactions: Vec<Reaction>,
        events: Vec<Event>,
        notices: Option<notifications::Window>,
    ) -> Result<Ticket<LinkedCommit>> {
        whatsapp_text::validate(&account, &rows, &reactions, &events)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::Ingest(
                account, rows, reactions, events, notices, reply,
            ))
        })
    }

    pub fn review_whatsapp_quote(
        &self,
        account: Scope,
        chat: ConversationId,
        id: i64,
        group: bool,
    ) -> Result<Ticket<QuoteReview>> {
        if account == [0; 32] || chat <= 0 || id <= 0 {
            return Err(Error::Invalid("linked quoted target"));
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::QuoteReview(account, chat, id, group, reply))
        })
    }

    pub fn whatsapp_find_page(
        &self,
        route: Route,
        query: &str,
        cursor: Option<find::Cursor>,
    ) -> Result<Ticket<find::Page>> {
        find::validate(route, query, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::FindPage(
                Box::new((route, query.into(), cursor)),
                reply,
            ))
        })
    }

    pub fn whatsapp_group_sender_page(
        &self,
        route: Route,
        source: i64,
        cursor: Option<find::Cursor>,
    ) -> Result<Ticket<find::Page>> {
        find::validate_group_sender(route, source, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::GroupSenderPage(
                Box::new((route, source, cursor)),
                reply,
            ))
        })
    }

    pub fn whatsapp_group_sender_context(
        &self,
        route: Route,
        source: i64,
        target: i64,
    ) -> Result<Ticket<crate::MessageContext>> {
        find::validate_group_sender(route, source, None)?;
        if target <= 0 {
            return Err(Error::MissingReference);
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::GroupSenderContext(
                Box::new((route, source, target)),
                reply,
            ))
        })
    }

    pub fn whatsapp_saved_group_mentions(
        &self,
        route: Route,
    ) -> Result<Ticket<Vec<group_mentions::SavedMention>>> {
        group_mentions::validate_saved(route)?;
        self.submit(|reply| Command::WhatsAppText(Request::SavedGroupMentions(route, reply)))
    }

    pub fn whatsapp_saved_group_mention_context(
        &self,
        route: Route,
        choice: group_mentions::Choice,
    ) -> Result<Ticket<Vec<group_mentions::ContextRow>>> {
        group_mentions::validate_context(route, choice)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SavedGroupMentionContext(
                Box::new((route, choice)),
                reply,
            ))
        })
    }

    pub fn whatsapp_date_context(
        &self,
        route: Route,
        day: find::UtcDay,
    ) -> Result<Ticket<Option<crate::MessageContext>>> {
        route.validate()?;
        self.submit(|reply| Command::WhatsAppText(Request::DateContext(route, day, reply)))
    }

    pub fn whatsapp_find_context(
        &self,
        route: Route,
        query: &str,
        message: i64,
    ) -> Result<Ticket<crate::MessageContext>> {
        find::validate(route, query, None)?;
        if message <= 0 {
            return Err(Error::Invalid("linked Find target"));
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::FindContext(
                Box::new((route, query.into(), message)),
                reply,
            ))
        })
    }

    pub fn whatsapp_reaction_details_lookup(
        &self,
        route: Route,
        message: i64,
        include_names: bool,
    ) -> Result<Ticket<reaction_details::Lookup>> {
        route.validate()?;
        if message <= 0 {
            return Err(Error::MissingReference);
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReactionDetailsLookup(
                route,
                message,
                include_names,
                reply,
            ))
        })
    }

    pub fn whatsapp_reaction_details(
        &self,
        lookup: reaction_details::Lookup,
        matches: reaction_details::ActorMatches,
    ) -> Result<Ticket<reaction_details::Details>> {
        matches.validate()?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReactionDetails(Box::new((lookup, matches)), reply))
        })
    }

    pub fn whatsapp_quote_context(
        &self,
        route: Route,
        source: i64,
        target: i64,
    ) -> Result<Ticket<crate::MessageContext>> {
        find::validate_quote_jump(route, source, target)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::QuoteContext(
                Box::new((route, source, target)),
                reply,
            ))
        })
    }

    pub fn whatsapp_send_review(
        &self,
        route: Route,
        filter: send_review::Filter,
        cursor: Option<send_review::Cursor>,
    ) -> Result<Ticket<send_review::Page>> {
        send_review::validate(route, filter, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SendReview(
                Box::new((route, filter, cursor)),
                reply,
            ))
        })
    }

    pub fn review_never_dispatched(
        &self,
        source: send_review::restore::Candidate,
    ) -> Result<Ticket<send_review::restore::Review>> {
        source.validate()?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewNeverDispatched(Box::new(source), reply))
        })
    }

    pub fn restore_never_dispatched(
        &self,
        reviewed: send_review::restore::Reviewed,
    ) -> Result<Ticket<send_review::restore::Outcome>> {
        reviewed.validate()?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::RestoreNeverDispatched(Box::new(reviewed), reply))
        })
    }

    pub fn whatsapp_unread_page(
        &self,
        route: Route,
        cursor: Option<unread::Cursor>,
    ) -> Result<Ticket<unread::Page>> {
        unread::validate(route, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::UnreadPage(Box::new((route, cursor)), reply))
        })
    }

    pub fn whatsapp_unread_original(
        &self,
        route: Route,
        choice: unread::OriginalChoice,
    ) -> Result<Ticket<unread::Original>> {
        unread::validate_original(route, choice)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::UnreadOriginal(Box::new((route, choice)), reply))
        })
    }

    pub fn whatsapp_shared_media(
        &self,
        route: Route,
        filter: shelf::Filter,
        cursor: Option<shelf::Cursor>,
    ) -> Result<Ticket<shelf::Page>> {
        shelf::validate(route, filter, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SharedMedia(
                Box::new((route, filter, cursor)),
                reply,
            ))
        })
    }

    pub fn whatsapp_shared_links(
        &self,
        route: Route,
        cursor: Option<link_previews::ShelfCursor>,
    ) -> Result<Ticket<link_previews::ShelfPage>> {
        link_previews::validate_shelf(route, cursor)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SharedLinks(Box::new((route, cursor)), reply))
        })
    }

    pub fn whatsapp_shared_media_original(
        &self,
        route: Route,
        choice: shelf::OriginalChoice,
    ) -> Result<Ticket<shelf::Original>> {
        shelf::validate_original(route, choice)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SharedMediaOriginal(
                Box::new((route, choice)),
                reply,
            ))
        })
    }

    pub fn whatsapp_page_with_previews(
        &self,
        route: Route,
        limit: usize,
        mentions: bool,
    ) -> Result<Ticket<TimelinePage>> {
        route.validate()?;
        if !(1..=100).contains(&limit) {
            return Err(crate::Error::Invalid("linked timeline page limit").into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::TimelineWithPreviews(route, limit, mentions, reply))
        })
    }

    pub fn read_whatsapp_link_preview(
        &self,
        route: Route,
        message: i64,
    ) -> Result<Ticket<LinkPreview>> {
        route.validate()?;
        if message <= 0 {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| Command::WhatsAppText(Request::ReadLinkPreview(route, message, reply)))
    }

    pub fn read_whatsapp_location(
        &self,
        route: Route,
        message: i64,
    ) -> Result<Ticket<Coordinates>> {
        route.validate()?;
        if message <= 0 {
            return Err(Error::MissingReference);
        }
        self.submit(|reply| Command::WhatsAppText(Request::ReadLocation(route, message, reply)))
    }

    pub fn linked_media_reference(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
    ) -> Result<Ticket<LinkedMediaReference>> {
        if scope == [0; 32] || chat <= 0 || message <= 0 {
            return Err(Error::Invalid("linked attachment reference"));
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::MediaReference(scope, chat, message, reply))
        })
    }

    pub fn linked_whatsapp_chats(&self) -> Result<Ticket<Vec<LinkedChat>>> {
        self.submit(|reply| Command::WhatsAppText(Request::Chats(reply)))
    }
    pub fn whatsapp_recent_chat(&self) -> Result<Ticket<Option<Route>>> {
        self.submit(|reply| Command::WhatsAppText(Request::RecentChat(reply)))
    }

    pub fn remember_whatsapp_chat(&self, route: Option<Route>) -> Result<Ticket<()>> {
        if let Some(route) = route {
            route.validate()?;
        }
        self.submit(|reply| Command::WhatsAppText(Request::RememberChat(route, reply)))
    }

    pub fn whatsapp_draft_presence(&self) -> Result<Ticket<Vec<Route>>> {
        self.submit(|reply| Command::WhatsAppText(Request::DraftPresence(reply)))
    }

    pub fn whatsapp_compose_draft(&self, route: Route) -> Result<Ticket<Snapshot>> {
        route.validate()?;
        self.submit(|reply| Command::WhatsAppText(Request::ComposeDraft(route, reply)))
    }

    pub fn save_whatsapp_compose(
        &self,
        version: Version,
        body: &str,
        quote: Option<QuoteChoice>,
    ) -> Result<Ticket<Version>> {
        version.validate()?;
        compose_drafts::validate_body(body)?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::SaveComposeDraft(
                Box::new(SaveCompose {
                    version,
                    body: body.into(),
                    quote,
                }),
                reply,
            ))
        })
    }

    pub fn authorize_whatsapp_text(&self, send: AuthorizeText) -> Result<Ticket<AuthorizedText>> {
        send.validate()?;
        self.submit(|reply| Command::WhatsAppText(Request::Authorize(Box::new(send), reply)))
    }

    pub fn settle_whatsapp_text(
        &self,
        account: Scope,
        chat: ConversationId,
        attempt: Attempt,
        outcome: Submission,
    ) -> Result<Ticket<()>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::Settle(account, chat, attempt, outcome, reply))
        })
    }
    pub fn update_whatsapp_contacts(
        &self,
        scope: Scope,
        rows: Vec<ContactChange>,
    ) -> Result<Ticket<()>> {
        contacts::validate(scope, &rows)?;
        self.submit(|reply| Command::WhatsAppText(Request::ContactChanges(scope, rows, reply)))
    }

    pub fn mark_whatsapp_contacts_incomplete(&self, scope: Scope) -> Result<Ticket<()>> {
        self.submit(|reply| Command::WhatsAppText(Request::ContactGap(scope, reply)))
    }

    pub fn whatsapp_blocked_contact_names(
        &self,
        scope: Scope,
        peers: Vec<Scope>,
    ) -> Result<Ticket<Vec<String>>> {
        if !contacts::valid_blocked_peers(scope, &peers) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::BlockedContactNames(scope, peers, reply))
        })
    }

    pub fn whatsapp_directory(&self, scope: Scope) -> Result<Ticket<LinkedDirectory>> {
        self.submit(|reply| Command::WhatsAppText(Request::Directory(scope, reply)))
    }

    pub fn review_group_create(
        &self,
        scope: Scope,
        selected: Vec<group_create::MemberSelection>,
    ) -> Result<Ticket<Vec<group_create::MemberRoute>>> {
        if !group_create::valid_members(scope, &selected) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewGroupCreate(scope, selected, reply))
        })
    }

    pub fn save_created_whatsapp_group(
        &self,
        scope: Scope,
        group: group_create::CreatedGroup,
    ) -> Result<Ticket<LinkedChat>> {
        if !group.valid(scope) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| Command::WhatsAppText(Request::SaveCreatedGroup(scope, group, reply)))
    }

    pub fn open_looked_up_direct(
        &self,
        scope: Scope,
        verified: LookedUpDirect,
    ) -> Result<Ticket<LinkedChat>> {
        if !verified.valid(scope) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::OpenLookedUpDirect(scope, verified, reply))
        })
    }

    pub fn open_whatsapp_self_chat(
        &self,
        scope: Scope,
        capsule: Vec<u8>,
    ) -> Result<Ticket<LinkedChat>> {
        if !whatsapp_text::self_chat::valid_route(scope, &capsule) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| Command::WhatsAppText(Request::OpenSelfChat(scope, capsule, reply)))
    }

    pub fn open_whatsapp_contact(
        &self,
        scope: Scope,
        choice: ContactChoice,
    ) -> Result<Ticket<LinkedChat>> {
        self.submit(|reply| Command::WhatsAppText(Request::OpenContact(scope, choice, reply)))
    }
    pub fn store_whatsapp_stars(
        &self,
        scope: Scope,
        observations: Vec<stars::Observation>,
    ) -> Result<Ticket<u64>> {
        stars::valid(scope, &observations)?;
        self.submit(|reply| Command::WhatsAppText(Request::Stars(scope, observations, reply)))
    }

    pub fn store_whatsapp_inbox_settings(
        &self,
        scope: Scope,
        rows: Vec<observed_inbox::Observation>,
    ) -> Result<Ticket<()>> {
        observed_inbox::validate(scope, &rows)?;
        self.submit(|reply| Command::WhatsAppText(Request::ObserveInbox(scope, rows, reply)))
    }

    pub fn mark_whatsapp_inbox_gap(&self, scope: Scope) -> Result<Ticket<()>> {
        self.submit(|reply| Command::WhatsAppText(Request::InboxGap(scope, reply)))
    }

    pub fn authorize_whatsapp_setting(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: observed_inbox::SettingChoice,
        reviewed_title: String,
        setting: observed_inbox::Setting,
    ) -> Result<Ticket<observed_inbox::AuthorizedSetting>> {
        if !setting.valid() || !(1..=256).contains(&reviewed_title.len()) {
            return Err(crate::Error::Invalid("linked setting review").into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeSetting(
                scope,
                chat,
                choice,
                reviewed_title,
                setting,
                reply,
            ))
        })
    }

    pub fn whatsapp_inbox_settings(
        &self,
        scope: Scope,
        filter: observed_inbox::Filter,
        before: Option<observed_inbox::Cursor>,
        mask: bool,
    ) -> Result<Ticket<observed_inbox::Page>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::ObservedInbox(scope, filter, before, mask, reply))
        })
    }

    pub fn review_whatsapp_read_receipt(
        &self,
        scope: Scope,
        peer: Scope,
        chat: ConversationId,
        message: i64,
    ) -> Result<Ticket<read::Review>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewReadReceipt(
                scope, peer, chat, message, reply,
            ))
        })
    }

    pub fn authorize_whatsapp_read_receipt(
        &self,
        scope: Scope,
        peer: Scope,
        chat: ConversationId,
        choice: read::Choice,
    ) -> Result<Ticket<read::Authorized>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeReadReceipt(
                scope, peer, chat, choice, reply,
            ))
        })
    }

    pub fn review_whatsapp_message_action(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
        group: bool,
        direct_reactor: Option<Scope>,
    ) -> Result<Ticket<outgoing::MessageReview>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewMessageAction(
                scope,
                chat,
                message,
                group,
                direct_reactor,
                reply,
            ))
        })
    }

    pub fn authorize_whatsapp_message_action(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: outgoing::MessageChoice,
        action: outgoing::MessageAction,
    ) -> Result<Ticket<outgoing::AuthorizedMessageAction>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeMessageAction(
                scope, chat, choice, action, reply,
            ))
        })
    }

    pub fn review_whatsapp_star(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
    ) -> Result<Ticket<stars::StarReview>> {
        self.submit(|reply| Command::WhatsAppText(Request::ReviewStar(scope, chat, message, reply)))
    }

    pub fn authorize_whatsapp_star(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: stars::StarChoice,
        starred: bool,
    ) -> Result<Ticket<stars::AuthorizedStar>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeStar(scope, chat, choice, starred, reply))
        })
    }

    pub fn mark_whatsapp_star_gap(&self, scope: Scope) -> Result<Ticket<()>> {
        self.submit(|reply| Command::WhatsAppText(Request::StarGap(scope, reply)))
    }

    pub fn whatsapp_stars(
        &self,
        scope: Scope,
        chat: ConversationId,
        before: Option<stars::Cursor>,
    ) -> Result<Ticket<stars::Page>> {
        self.submit(|reply| Command::WhatsAppText(Request::StarPage(scope, chat, before, reply)))
    }

    pub fn view_whatsapp_star(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: stars::Choice,
    ) -> Result<Ticket<crate::MessageContext>> {
        self.submit(|reply| Command::WhatsAppText(Request::ViewStar(scope, chat, choice, reply)))
    }

    pub fn whatsapp_account_stars(
        &self,
        scope: Scope,
        before: Option<stars::account::Cursor>,
    ) -> Result<Ticket<stars::account::Page>> {
        self.submit(|reply| Command::WhatsAppText(Request::AccountStarPage(scope, before, reply)))
    }

    pub fn view_whatsapp_account_star(
        &self,
        scope: Scope,
        choice: stars::account::Choice,
    ) -> Result<Ticket<stars::account::View>> {
        self.submit(|reply| Command::WhatsAppText(Request::AccountStarView(scope, choice, reply)))
    }

    pub fn whatsapp_group_details_target(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
    ) -> Result<Ticket<group_details::Target>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::GroupDetailsTarget(scope, chat, peer, reply))
        })
    }

    pub fn whatsapp_group_details_names(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
        rows: Vec<Option<Scope>>,
    ) -> Result<Ticket<group_details::KnownRoster>> {
        if !(1..=group_details::MAX_ROSTER_ROWS).contains(&rows.len()) {
            return Err(crate::Error::Invalid("linked roster names bound").into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::GroupDetailsNames(scope, chat, peer, rows, reply))
        })
    }

    pub fn authorize_whatsapp_group_member(
        &self,
        scope: Scope,
        chat: ConversationId,
        peer: Scope,
        member: group_details::SavedMember,
    ) -> Result<Ticket<group_details::MemberTarget>> {
        if !member.valid(scope) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeGroupMember(
                scope, chat, peer, member, reply,
            ))
        })
    }

    pub fn update_whatsapp_groups(
        &self,
        scope: Scope,
        rows: Vec<GroupChange>,
    ) -> Result<Ticket<Vec<LinkedChat>>> {
        groups::validate(scope, &rows)?;
        self.submit(|reply| Command::WhatsAppText(Request::GroupFacts(scope, rows, reply)))
    }
    pub fn bind_whatsapp_receipt(
        &self,
        scope: Scope,
        chat: ConversationId,
        attempt: Attempt,
        peer: Scope,
        key: Scope,
        capsule: Vec<u8>,
    ) -> Result<Ticket<()>> {
        if !(29..=156).contains(&capsule.len()) {
            return Err(crate::Error::Invalid("linked outgoing target").into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::BindReceipt(
                scope, chat, attempt, peer, key, capsule, reply,
            ))
        })
    }

    pub fn review_whatsapp_own(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
        kind: own::Kind,
    ) -> Result<Ticket<own::Review>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewOwn(scope, chat, message, kind, reply))
        })
    }

    pub fn authorize_whatsapp_own(
        &self,
        scope: Scope,
        chat: ConversationId,
        choice: own::Choice,
        action: own::Action,
    ) -> Result<Ticket<own::Authorized>> {
        action.validate()?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeOwn(scope, chat, choice, action, reply))
        })
    }

    pub fn can_view_recent_contact_card(&self, route: Route, key: Scope) -> Result<Ticket<()>> {
        self.submit(|reply| Command::WhatsAppText(Request::RecentContactCard(route, key, reply)))
    }

    pub fn review_direct_poll_vote(
        &self,
        scope: Scope,
        peer: Scope,
        chat: ConversationId,
        message: i64,
    ) -> Result<Ticket<whatsapp_text::polls::VoteReview>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewDirectPollVote(
                scope, peer, chat, message, reply,
            ))
        })
    }

    pub fn review_group_poll_vote(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
        target: SendTarget,
    ) -> Result<Ticket<whatsapp_text::polls::VoteReview>> {
        if message <= 0
            || !whatsapp_text::group_details::eligible_group_destination(scope, chat, &target)
        {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewGroupPollVote(
                scope, chat, message, target, reply,
            ))
        })
    }

    pub fn whatsapp_reviewed_direct_destination(
        &self,
        scope: Scope,
        chat: ConversationId,
        target: SendTarget,
    ) -> Result<Ticket<Vec<u8>>> {
        if !whatsapp_text::eligible_direct_destination(scope, chat, &target) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewedDirectRoute(scope, chat, target, reply))
        })
    }

    pub fn review_own_forward(
        &self,
        route: Route,
        message: i64,
    ) -> Result<Ticket<forwarding::Review>> {
        route.validate()?;
        if route.group || route.account == route.peer || message <= 0 {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| Command::WhatsAppText(Request::ReviewOwnForward(route, message, reply)))
    }

    pub fn authorize_own_private_removal(
        &self,
        reviewed: forwarding::Source,
    ) -> Result<Ticket<forwarding::AuthorizedPrivateRemoval>> {
        reviewed.validate()?;
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeOwnPrivateRemoval(
                Box::new(reviewed),
                reply,
            ))
        })
    }

    pub fn authorize_own_forward(
        &self,
        source: forwarding::Source,
        destination: ConversationId,
        target: SendTarget,
    ) -> Result<Ticket<forwarding::Authorized>> {
        source.validate()?;
        if !forwarding::valid_destination(source, destination, &target) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeOwnForward(
                Box::new((source, destination, target)),
                reply,
            ))
        })
    }

    pub fn authorize_own_group_forward(
        &self,
        source: forwarding::Source,
        destination: ConversationId,
        target: SendTarget,
    ) -> Result<Ticket<forwarding::Authorized>> {
        source.validate()?;
        if !forwarding::valid_group_destination(source, destination, &target) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::AuthorizeOwnGroupForward(
                Box::new((source, destination, target)),
                reply,
            ))
        })
    }

    pub fn review_group_destination(
        &self,
        scope: Scope,
        chat: ConversationId,
        target: SendTarget,
    ) -> Result<Ticket<whatsapp_text::group_details::ReviewedGroupDestination>> {
        if !whatsapp_text::group_details::eligible_group_destination(scope, chat, &target) {
            return Err(crate::Error::MissingReference.into());
        }
        self.submit(|reply| {
            Command::WhatsAppText(Request::ReviewedGroupDestination(
                scope, chat, target, reply,
            ))
        })
    }

    pub fn whatsapp_block_contact(
        &self,
        scope: Scope,
        choice: contacts::BlockContactChoice,
    ) -> Result<Ticket<contacts::BlockContactTarget>> {
        self.submit(|reply| Command::WhatsAppText(Request::BlockContact(scope, choice, reply)))
    }

    pub fn whatsapp_group_receipt_target(
        &self,
        scope: Scope,
        chat: ConversationId,
        message: i64,
    ) -> Result<Ticket<GroupReceiptTarget>> {
        self.submit(|reply| {
            Command::WhatsAppText(Request::GroupReceiptTarget(scope, chat, message, reply))
        })
    }

    pub fn apply_whatsapp_receipts(
        &self,
        scope: Scope,
        rows: Vec<Receipt>,
    ) -> Result<Ticket<Vec<ConversationId>>> {
        receipts::validate(scope, &rows)?;
        self.submit(|reply| Command::WhatsAppText(Request::Receipts(scope, rows, reply)))
    }
}
