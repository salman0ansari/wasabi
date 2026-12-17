//! Deliberately loaded live group details. Snapshot, current role and roster
//! never move to another selection, actor, session or Workspace.
mod member_picker;
mod mentions;
mod pending_join_requests;
use std::{collections::BTreeSet, sync::atomic::Ordering, time::Duration};

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        compose_drafts::Route,
        contacts::LinkedDirectory,
        group_details::{KnownRoster, MemberTarget, SavedMember, Target},
    },
};

use crate::{durable_text::DurableText, inbox, model::Model, shell, timeline};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{
        GroupChange, GroupEditingReview, GroupInfoData, GroupJoinRequestsOffer,
        GroupJoinRequestsOutcome, GroupLeaveOutcome, GroupMemberAddMode, GroupMemberAddReview,
        GroupMemberAddStatus, GroupMemberChange, GroupMemberOutcome, GroupNameEdit,
        GroupPropertyChange, GroupPropertyKind, GroupPropertyOutcome, INVITE_PREVIEW_NS,
        INVITE_URL_PREFIX, InviteLink, MAX_GROUP_DESCRIPTION, MAX_NEW_GROUP_NAME, MEMBER_REVIEW_NS,
        Mutation, RosterRole, Scope, boot_ns, member_review_live, new_group_name_valid,
        valid_group_description, valid_invite_code,
    },
};

use member_picker::Picker;
use pending_join_requests::{Names as JoinRequestNames, ResultView as JoinRequestsView};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    epoch: u64,
    actor: u128,
    window: u64,
    selection: u64,
    chat: u64,
    account: Scope,
    peer: Scope,
}

impl Visit {
    fn capture(
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> Option<Self> {
        let chat = model.active_id()?;
        let route = durable.whatsapp_chat_route(chat)?;
        let visit = Self {
            epoch: worker.epoch,
            actor: durable.reading_scope_nonce(),
            window: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat,
            account: route.account,
            peer: route.peer,
        };
        visit.current(ctx, model, durable, worker).then_some(visit)
    }

    fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> bool {
        self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(scope) if scope==self.account)
            && self.actor == durable.reading_scope_nonce()
            && self.window == shell::view_session_id(ctx)
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && inbox::ordinary_linked_route(ctx, durable, self.chat)
            && !timeline::find_open(ctx, self.chat)
            && durable.context_chat(self.chat).is_none()
            && !durable.history_pending(self.chat)
            && !durable.archived_locally(self.chat)
            && durable.whatsapp_chat_route(self.chat).is_some_and(|route| {
                route.group && route.account == self.account && route.peer == self.peer
            })
            && !closing(ctx)
    }
}

enum Stage {
    Review,
    Authorize(Ticket<Target>),
    Waiting,
    Names(GroupInfoData, Ticket<KnownRoster>),
    Show(Loaded),
    Mentions(Loaded, mentions::Page),
    ReviewInvite(Loaded),
    AuthorizeInvite(Loaded, Ticket<Target>),
    WaitingInvite(Loaded),
    InviteResult(Loaded, Invitation),
    ReviewJoinRequests(Loaded),
    AuthorizeJoinRequests(Loaded, Ticket<Target>),
    WaitingJoinRequests(Loaded),
    JoinRequestNames(Loaded, JoinRequestNames),
    JoinRequestResult(Loaded, JoinRequestsView),
    Edit(Loaded, String),
    EditName(Loaded, String),
    Confirm(Loaded, GroupPropertyChange),
    AuthorizeProperty(Scope, GroupPropertyChange, Ticket<Target>),
    WaitingProperty,
    PropertyResult(GroupPropertyOutcome, GroupPropertyKind),
    ReviewLeave(Loaded),
    AuthorizeLeave(Scope, Ticket<Target>),
    WaitingLeave,
    LeaveResult(GroupLeaveOutcome),
    ReviewMember(Loaded, usize, GroupMemberChange),
    AddDirectory(Loaded, Ticket<LinkedDirectory>),
    ChooseAdd(Loaded, Picker),
    ReviewAdd(Loaded, Picker, usize),
    AuthorizeMember(MemberReview, Ticket<MemberTarget>),
    WaitingMember,
    MemberResult(GroupMemberChange, GroupMemberOutcome),
    Unavailable,
}

enum Invitation {
    Ready { link: InviteLink, shown: bool },
    Copied,
    Expired,
    Unavailable,
}

struct Loaded {
    snapshot: GroupInfoData,
    mentions_until_ns: Option<u64>,
    names: KnownRoster,
    // Only this loaded visit owns the name filter, never the profile or worker.
    roster_query: String,
}

#[derive(Clone, Copy)]
struct MemberReview {
    change: GroupMemberChange,
    proof: Scope,
    until_ns: u64,
}

impl Loaded {
    fn new(snapshot: GroupInfoData, names: KnownRoster) -> Self {
        Self {
            mentions_until_ns: mentions::deadline(&snapshot),
            snapshot,
            names,
            roster_query: String::new(),
        }
    }

    fn join_requests_offer(&self) -> Option<GroupJoinRequestsOffer> {
        self.snapshot.join_requests.filter(|offer| offer.live())
    }

    fn invite_subject(&self) -> Option<&str> {
        if self
            .snapshot
            .roster
            .iter()
            .any(|row| row.mine && row.role.can_edit_group())
        {
            self.snapshot.subject.as_deref()
        } else {
            None
        }
    }

    fn review_member(
        &self,
        index: usize,
        change: GroupMemberChange,
    ) -> Option<(&SavedMember, MemberReview)> {
        let row = self.snapshot.roster.get(index)?;
        let proof = match change {
            GroupMemberChange::Remove if row.role == RosterRole::Member => row.remove_proof?,
            role_change if GroupMemberChange::for_role(row.role) == Some(role_change) => {
                row.role_proof?
            }
            _ => return None,
        };
        let until_ns = self.snapshot.member_until_ns?;
        let member = self.names.get(index)?.as_ref()?;
        let folded = member.label.to_lowercase();
        if self.names.iter().enumerate().any(|(other, entry)| {
            other != index
                && entry.as_ref().is_some_and(|saved| {
                    saved.ending == member.ending && saved.label.to_lowercase() == folded
                })
        }) {
            return None;
        }
        Some((
            member,
            MemberReview {
                change,
                proof,
                until_ns,
            },
        ))
    }

    fn addition(&self) -> Option<MemberReview> {
        Some(MemberReview {
            change: GroupMemberChange::Add,
            proof: self.snapshot.add_proof?,
            until_ns: self.snapshot.member_until_ns?,
        })
    }

    fn mentions_route(
        &self,
        ctx: &Context,
        durable: &DurableText,
        visit: Visit,
        worker: &Session,
    ) -> Option<Route> {
        let remaining = self.mentions_until_ns?.checked_sub(boot_ns()?)?;
        if !(1..=MEMBER_REVIEW_NS).contains(&remaining)
            || worker.unlink_requested()
            || worker.private_removals_incomplete.load(Ordering::Acquire)
            || !ctx.input(|i| i.focused && !i.viewport().close_requested())
            || durable.linked_date_open(visit.chat)
        {
            return None;
        }
        let route = durable.whatsapp_compose_route(visit.chat).filter(|route| {
            route.group && route.account == visit.account && route.peer == visit.peer
        })?;
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        Some(route)
    }

    fn member_live(&self, ctx: &Context, worker: &Session) -> bool {
        if worker.contacts_incomplete.load(Ordering::Acquire) {
            return false;
        }
        let Some(remaining) = self
            .snapshot
            .member_until_ns
            .and_then(|until| until.checked_sub(boot_ns()?))
            .filter(|remaining| (1..=MEMBER_REVIEW_NS).contains(remaining))
        else {
            return false;
        };
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        true
    }
}

#[derive(Clone, Copy, Default)]
enum Action {
    #[default]
    None,
    Load,
    ViewMentions,
    Mention(mentions::Action),
    ReviewInvite,
    RequestInvite,
    ReviewJoinRequests,
    LoadJoinRequests,
    ShowInvite,
    CopyInvite,
    Edit,
    EditName,
    Remove,
    Review,
    Confirm,
    ReviewLeave,
    ReviewPosting,
    ReviewEditing,
    ReviewMemberAddMode,
    ConfirmLeave,
    PickMember(usize, GroupMemberChange),
    ConfirmMember,
    OpenAdd,
    PickAdd(usize),
    ConfirmAdd,
    BackAdd,
    Cancel,
}

struct View {
    visit: Visit,
    stage: Stage,
    armed: bool,
    mention_attestation_changed: bool,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    pending: Option<(Visit, u64)>,
    pending_invite: Option<(Visit, u64)>,
    pending_join_requests: Option<(Visit, u64)>,
    pending_property: Option<(Visit, u64, GroupPropertyKind)>,
    pending_leave: Option<(Visit, u64)>,
    pending_member_action: Option<(Visit, u64, GroupMemberChange)>,
    used_revisions: BTreeSet<(Scope, Scope)>,
    editor: Option<(Context, Id)>,
    epoch: Option<u64>,
}

const MAX_PROPERTY_ATTEMPTS: usize = 64;
const MAX_ROSTER_QUERY_CHARS: usize = 64;

fn member_add_label(mode: GroupMemberAddMode) -> &'static str {
    match mode {
        GroupMemberAddMode::AdminsOnly => "Only admins",
        GroupMemberAddMode::AllMembers => "All group members",
    }
}

fn closing(ctx: &Context) -> bool {
    ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
}

impl Panel {
    pub(super) fn available(
        &self,
        worker: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.view.is_none() && self.idle()
            && !durable.archived_locally(chat) && worker.is_some_and(|worker|
                worker.live.load(Ordering::Acquire) && matches!(worker.status(),Status::Linked(account)
                    if durable.whatsapp_chat_route(chat).is_some_and(|route|route.group && route.account==account)))
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        let Some(worker) = worker else {
            return;
        };
        let Some(visit) = Visit::capture(ctx, model, durable, worker) else {
            return;
        };
        if self.available(Some(worker), durable, visit.chat) {
            self.view = Some(View {
                visit,
                stage: Stage::Review,
                armed: false,
                mention_attestation_changed: false,
            });
            ctx.request_repaint();
        }
    }

    fn clear_editor(&mut self) {
        if let Some((ctx, id)) = self.editor.take() {
            egui::text_edit::TextEditState::default().store(&ctx, id);
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
    }

    pub(super) fn close(&mut self) {
        self.view = None;
        self.clear_editor();
    }

    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }

    /// Retire the whole local page before any matching change commits. The
    /// context deliberately has no per-neighbor identity to retain here.
    pub(super) fn mention_messages_changed(&mut self, account: Scope, events: &[Mutation]) {
        if let Some(view) = self.view.as_mut()
            && view.visit.account == account
            && events.iter().any(|event| event.peer == view.visit.peer)
            && let Stage::Mentions(_, page) = &mut view.stage
        {
            page.invalidate();
        }
    }

    pub(super) fn mention_group_changed(&mut self, account: Scope, changes: &[GroupChange]) {
        let Some(view) = self.view.as_mut().filter(|view| {
            view.visit.account == account
                && changes.iter().any(|change| change.peer == view.visit.peer)
        }) else {
            return;
        };
        view.mention_attestation_changed = true;
        if let Stage::Mentions(_, page) = &mut view.stage {
            page.invalidate();
        }
    }

    pub(super) fn leave_pending(&self) -> bool {
        self.pending_leave.is_some()
    }

    pub(super) fn member_action_pending(&self) -> bool {
        self.pending_member_action.is_some()
    }

    fn idle(&self) -> bool {
        self.pending.is_none()
            && self.pending_invite.is_none()
            && self.pending_join_requests.is_none()
            && self.pending_property.is_none()
            && self.pending_leave.is_none()
            && self.pending_member_action.is_none()
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
    ) {
        let epoch = worker.map(|worker| worker.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.close();
            self.pending = None;
            self.pending_invite = None;
            self.pending_join_requests = None;
            self.pending_property = None;
            self.pending_leave = None;
            self.pending_member_action = None;
            self.used_revisions.clear();
        }
        let Some(worker) = worker else {
            return;
        };
        if self
            .view
            .as_ref()
            .is_some_and(|view| !view.visit.current(ctx, model, durable, worker))
        {
            self.close();
        }
        if let Some((visit, seq)) = self.pending {
            let response = match worker.group_info_results.try_recv() {
                Ok((got, peer, result)) if seq == got && peer == visit.peer => Some(result),
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(None),
            };
            if let Some(response) = response {
                self.pending = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(view.stage, Stage::Waiting)
                {
                    view.stage = match response {
                        Some(snapshot) => {
                            let names = durable.known_group_names(
                                visit.chat,
                                visit.account,
                                visit.peer,
                                snapshot
                                    .roster
                                    .iter()
                                    .map(|member| member.directory_peer)
                                    .collect(),
                            );
                            match names {
                                Ok(ticket) => Stage::Names(snapshot, ticket),
                                Err(_) => Stage::Show(Loaded::new(snapshot, Vec::new())),
                            }
                        }
                        None => Stage::Unavailable,
                    };
                }
                ctx.request_repaint();
            }
        }
        if let Some((visit, sequence)) = self.pending_invite {
            let result = match worker.group_invite_results.try_recv() {
                Ok((seen, scope, peer, value))
                    if seen == sequence && scope == visit.account && peer == visit.peer =>
                {
                    Some(value)
                }
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(None),
            };
            if let Some(result) = result {
                self.pending_invite = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(&view.stage, Stage::WaitingInvite(_))
                    && let Stage::WaitingInvite(loaded) =
                        std::mem::replace(&mut view.stage, Stage::Unavailable)
                {
                    let status =
                        result
                            .filter(InviteLink::live)
                            .map_or(Invitation::Unavailable, |link| Invitation::Ready {
                                link,
                                shown: false,
                            });
                    view.stage = Stage::InviteResult(loaded, status);
                    view.armed = false;
                }
                ctx.request_repaint();
            }
        }
        if let Some((visit, sequence)) = self.pending_join_requests {
            let result = match worker.group_join_requests_results.try_recv() {
                Ok(reply)
                    if reply.sequence == sequence
                        && reply.scope == visit.account
                        && reply.peer == visit.peer =>
                {
                    Some(reply.outcome)
                }
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(GroupJoinRequestsOutcome::Unavailable),
            };
            if let Some(result) = result {
                self.pending_join_requests = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(&view.stage, Stage::WaitingJoinRequests(_))
                    && let Stage::WaitingJoinRequests(loaded) =
                        std::mem::replace(&mut view.stage, Stage::Unavailable)
                {
                    view.stage = match result {
                        GroupJoinRequestsOutcome::TooMany => {
                            Stage::JoinRequestResult(loaded, JoinRequestsView::TooMany)
                        }
                        GroupJoinRequestsOutcome::Snapshot { until_ns, peers }
                            if super::wire::join_requests_remaining(until_ns).is_some()
                                && loaded
                                    .snapshot
                                    .join_requests
                                    .and_then(super::wire::join_requests_expiry)
                                    .is_some_and(|limit| until_ns <= limit) =>
                        {
                            let len = peers.len();
                            if peers.is_empty()
                                || worker.contacts_incomplete.load(Ordering::Acquire)
                            {
                                let result = JoinRequestsView::snapshot(until_ns, vec![None; len]);
                                Stage::JoinRequestResult(loaded, result)
                            } else if let Ok(ticket) = durable.known_group_names(
                                visit.chat,
                                visit.account,
                                visit.peer,
                                peers.into_iter().map(Some).collect(),
                            ) {
                                Stage::JoinRequestNames(
                                    loaded,
                                    JoinRequestNames::new(until_ns, len, ticket),
                                )
                            } else {
                                Stage::JoinRequestResult(loaded, JoinRequestsView::Unavailable)
                            }
                        }
                        _ => Stage::JoinRequestResult(loaded, JoinRequestsView::Unavailable),
                    };
                    view.armed = false;
                }
                ctx.request_repaint();
            }
        }
        if let Some((visit, sequence, kind)) = self.pending_property {
            let response = match worker.group_property_results.try_recv() {
                Ok((got, peer, outcome)) if sequence == got && peer == visit.peer => Some(outcome),
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(GroupPropertyOutcome::Unknown),
            };
            if let Some(outcome) = response {
                self.pending_property = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(view.stage, Stage::WaitingProperty)
                {
                    view.stage = Stage::PropertyResult(outcome, kind);
                }
                ctx.request_repaint();
            }
        }
        if let Some((visit, sequence)) = self.pending_leave {
            let result = match worker.group_leave_results.try_recv() {
                Ok((seen, peer, outcome)) if sequence == seen && peer == visit.peer => {
                    Some(outcome)
                }
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(GroupLeaveOutcome::Unknown),
            };
            if let Some(outcome) = result {
                self.pending_leave = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(view.stage, Stage::WaitingLeave)
                {
                    view.stage = Stage::LeaveResult(outcome);
                }
                ctx.request_repaint();
            }
        }
        if let Some((visit, sequence, change)) = self.pending_member_action {
            let result = match worker.group_member_results.try_recv() {
                Ok((seen, scope, peer, kind, outcome))
                    if sequence == seen
                        && scope == visit.account
                        && peer == visit.peer
                        && kind == change =>
                {
                    Some(outcome)
                }
                Err(std::sync::mpsc::TryRecvError::Empty)
                    if worker.live.load(Ordering::Acquire) =>
                {
                    None
                }
                _ => Some(GroupMemberOutcome::Unknown),
            };
            if let Some(outcome) = result {
                self.pending_member_action = None;
                if let Some(view) = self.view.as_mut()
                    && view.visit == visit
                    && matches!(view.stage, Stage::WaitingMember)
                {
                    view.stage = Stage::MemberResult(change, outcome);
                }
                ctx.request_repaint();
            }
        }
        if !self.idle() {
            ctx.request_repaint_after(Duration::from_millis(60));
        }
    }

    fn can_change(&self, peer: Scope, revision: Option<Scope>) -> bool {
        self.idle()
            && self.used_revisions.len() < MAX_PROPERTY_ATTEMPTS
            && revision.is_some_and(|revision| !self.used_revisions.contains(&(peer, revision)))
    }

    fn can_change_posting(&self, ctx: &Context, peer: Scope, snapshot: &GroupInfoData) -> bool {
        let Some(remaining) = snapshot
            .posting_until_ns
            .and_then(|until| until.checked_sub(boot_ns()?))
            .filter(|remaining| (1..=MEMBER_REVIEW_NS).contains(remaining))
        else {
            return false;
        };
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        self.can_change(peer, snapshot.posting_revision)
    }

    fn editing_review(
        &self,
        ctx: &Context,
        peer: Scope,
        snapshot: &GroupInfoData,
    ) -> Option<(Scope, u64)> {
        let GroupEditingReview::Review { revision, until_ns } = snapshot.editing? else {
            return None;
        };
        let remaining = until_ns
            .checked_sub(boot_ns()?)
            .filter(|remaining| (1..=MEMBER_REVIEW_NS).contains(remaining))?;
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        self.can_change(peer, Some(revision))
            .then_some((revision, until_ns))
    }

    fn member_add_review(
        &self,
        ctx: &Context,
        peer: Scope,
        snapshot: &GroupInfoData,
    ) -> Option<(Scope, u64, GroupMemberAddMode)> {
        let status = snapshot.member_add?;
        let GroupMemberAddReview::Review { revision, until_ns } = status.review? else {
            return None;
        };
        let remaining = until_ns
            .checked_sub(boot_ns()?)
            .filter(|remaining| (1..=MEMBER_REVIEW_NS).contains(remaining))?;
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        self.can_change(peer, Some(revision))
            .then_some((revision, until_ns, status.current))
    }

    fn name_review(
        &self,
        ctx: &Context,
        peer: Scope,
        snapshot: &GroupInfoData,
    ) -> Option<(Scope, u64)> {
        let GroupNameEdit::Review { revision, until_ns } = snapshot.name_edit? else {
            return None;
        };
        let remaining = until_ns
            .checked_sub(boot_ns()?)
            .filter(|remaining| (1..=MEMBER_REVIEW_NS).contains(remaining))?;
        ctx.request_repaint_after(Duration::from_nanos(remaining));
        self.can_change(peer, Some(revision))
            .then_some((revision, until_ns))
    }

    fn authorize_member(
        &self,
        durable: &DurableText,
        worker: &Session,
        visit: Visit,
        change: GroupMemberChange,
        reviewed: Option<(&SavedMember, MemberReview)>,
    ) -> Stage {
        if let Some((member, review)) = reviewed
            && review.change == change
            && self.idle()
            && !worker.contacts_incomplete.load(Ordering::Acquire)
            && member_review_live(review.until_ns)
            && let Ok(ticket) = durable.authorize_whatsapp_group_member(
                visit.chat,
                visit.account,
                visit.peer,
                member.clone(),
            )
        {
            Stage::AuthorizeMember(review, ticket)
        } else {
            Stage::MemberResult(change, GroupMemberOutcome::NotStarted)
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: Option<&Session>,
        mention_reads_settled: bool,
    ) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            self.clear_editor();
            return;
        };
        if !view.visit.current(ctx, model, durable, worker) {
            self.clear_editor();
            return;
        }
        let visit = view.visit;
        let mentions_route =
            if self.idle() && mention_reads_settled && !view.mention_attestation_changed {
                match &view.stage {
                    Stage::Show(loaded) | Stage::Mentions(loaded, _) => {
                        loaded.mentions_route(ctx, durable, visit, worker)
                    }
                    _ => None,
                }
            } else {
                None
            };
        let mentions_ready = if let Stage::Mentions(_, page) = &mut view.stage {
            if mentions_route.is_some_and(|route| page.current(ctx, route)) {
                page.poll(ctx);
                true
            } else {
                page.invalidate();
                false
            }
        } else {
            false
        };
        if let Stage::InviteResult(_, invite) = &mut view.stage
            && matches!(&*invite, Invitation::Ready { link, .. } if !link.live())
        {
            *invite = Invitation::Expired;
        }
        let editor = Id::new((
            "linked-group-description",
            visit.window,
            visit.selection,
            visit.epoch,
        ));
        let name_editor = Id::new((
            "linked-group-name",
            visit.actor,
            visit.window,
            visit.selection,
            visit.epoch,
            visit.chat,
        ));
        let roster_filter = Id::new((
            "linked-group-roster-filter",
            visit.actor,
            visit.window,
            visit.selection,
            visit.epoch,
            visit.chat,
        ));
        let roster_owns_editor = self
            .editor
            .as_ref()
            .is_some_and(|(_, id)| *id == roster_filter);
        if matches!(&view.stage, Stage::Show(_)) {
            if !roster_owns_editor {
                self.clear_editor();
                self.editor = Some((ctx.clone(), roster_filter));
            }
        } else if roster_owns_editor {
            self.clear_editor();
        }
        let contact_filter = Id::new((
            "linked-group-add-filter",
            visit.window,
            visit.selection,
            visit.epoch,
        ));
        let dialog=egui::Modal::new(Id::new(("linked-group-info",visit.window,visit.chat))).show(ctx,|ui|{
            ui.set_width(465.0);
            ui.heading("WhatsApp group info");
            ui.label(&model.selected().name);
            if !matches!(&view.stage, Stage::Mentions(..)) {
                ui.weak(format!("Saved WhatsApp group #{}",visit.chat));
            }
            let mut action=Action::None;
            match &mut view.stage {
                Stage::Review=>{
                    ui.label("Load details from WhatsApp for this saved group. Nothing refreshes in the background, and this won’t change the group.");
                    let button=ui.add_enabled(view.armed && self.pending.is_none(),egui::Button::new("Load group info"));
                    if fresh_activation(ctx,&button) {action=Action::Load;}
                }
                Stage::Authorize(_)|Stage::Waiting|Stage::Names(..)|
                Stage::AuthorizeInvite(..)|Stage::WaitingInvite(..)|
                Stage::AuthorizeJoinRequests(..)|Stage::WaitingJoinRequests(..)|Stage::JoinRequestNames(..)|
                Stage::AuthorizeProperty(..)|Stage::WaitingProperty|Stage::AuthorizeLeave(..)|Stage::WaitingLeave|
                Stage::AddDirectory(..)|Stage::AuthorizeMember(..)|Stage::WaitingMember=>{
                    ui.spinner();
                    ctx.request_repaint_after(Duration::from_millis(60));
                }
                Stage::Mentions(_, page)=>{
                    if let Some(choice)=page.show(ui,durable,mentions_ready) {
                        action=Action::Mention(choice);
                    }
                }
                Stage::Show(loaded)=>{
                    if mentions_route.is_some() {
                        let button=ui.add_enabled(view.armed,egui::Button::new("Mentions of you…"))
                            .on_hover_text("Browse verified saved mentions without marking anything read");
                        if fresh_activation(ctx,&button) {
                            action=Action::ViewMentions;
                        }
                    }
                    let member_live=self.idle() && loaded.member_live(ctx,worker);
                    let (picked, filtered) = roster(ui, loaded, roster_filter, member_live, view.armed);
                    if filtered {
                        // Text input cannot also activate a row after it moves.
                        view.armed = false;
                        ctx.request_repaint();
                    }
                    if let Some((index, change)) = picked {
                        action = Action::PickMember(index, change);
                    }
                    if self.idle() && loaded.invite_subject().is_some() {
                        let invite = ui.add_enabled(view.armed, egui::Button::new("Group invite link…"));
                        if fresh_activation(ctx, &invite) { action = Action::ReviewInvite; }
                    }
                    if self.idle() && loaded.join_requests_offer().is_some() {
                        let requests = ui.add_enabled(view.armed, egui::Button::new("Pending join requests…"));
                        if fresh_activation(ctx, &requests) { action = Action::ReviewJoinRequests; }
                    }
                    if member_live && loaded.addition().is_some() {
                        let button=ui.add_enabled(view.armed,egui::Button::new("Add member…"));
                        if fresh_activation(ctx,&button){action=Action::OpenAdd;}
                    }
                    if loaded.snapshot.leave_attempted {
                        ui.weak("A leave attempt is already recorded for this saved group. Wasabi won’t repeat it. Check membership in WhatsApp.");
                    }else if loaded.snapshot.leave_revision.is_some(){
                        let review=ui.add_enabled(view.armed && self.pending_leave.is_none(),
                            egui::Button::new("Leave group on WhatsApp…"));
                        if fresh_activation(ctx,&review){action=Action::ReviewLeave;}
                    }
                    if loaded.snapshot.posting_pending {
                        ui.weak("A posting change is unconfirmed. Check who can post in WhatsApp; Wasabi won’t repeat or reverse it.");
                    } else if self.can_change_posting(ctx,visit.peer,&loaded.snapshot) {
                        let posting=ui.add_enabled(view.armed,egui::Button::new("Change who can post…"));
                        if fresh_activation(ctx,&posting) {action=Action::ReviewPosting;}
                    }
                    if let Some(editing) = loaded.snapshot.editing {
                        ui.weak(if loaded.snapshot.admin_editing { "Last loaded: Only admins can edit group info" }
                            else { "Last loaded: All members can edit group info" });
                        if matches!(editing, GroupEditingReview::Pending) {
                            ui.weak("An editing-permission change is unconfirmed. Check the group in WhatsApp. Wasabi won’t repeat it.");
                        } else if self.editing_review(ctx, visit.peer, &loaded.snapshot).is_some() {
                            let edit=ui.add_enabled(view.armed,egui::Button::new("Change who can edit group info…"));
                            if fresh_activation(ctx,&edit) {action=Action::ReviewEditing;}
                        }
                    }
                    if let Some(GroupMemberAddStatus { current, review }) = loaded.snapshot.member_add {
                        ui.weak(format!("Last loaded: {} can add members", member_add_label(current)));
                        if matches!(review, Some(GroupMemberAddReview::Pending)) {
                            ui.weak("A change to who can add members is unconfirmed. Wasabi won’t repeat it.");
                        } else if self.member_add_review(ctx, visit.peer, &loaded.snapshot).is_some() {
                            let button = ui.add_enabled(view.armed, egui::Button::new("Change who can add members…"));
                            if fresh_activation(ctx, &button) { action = Action::ReviewMemberAddMode; }
                        }
                    }
                    if matches!(loaded.snapshot.name_edit, Some(GroupNameEdit::Pending)) {
                        ui.weak("A group name change is unconfirmed. Check this group in WhatsApp. Wasabi won’t repeat it.");
                    } else if self.name_review(ctx,visit.peer,&loaded.snapshot).is_some() {
                        let name=ui.add_enabled(view.armed,egui::Button::new("Edit group name…"));
                        if fresh_activation(ctx,&name) {action=Action::EditName;}
                    }
                    if self.can_change(visit.peer,loaded.snapshot.description_revision) {
                        ui.horizontal_wrapped(|ui|{
                            let edit=ui.add_enabled(view.armed,egui::Button::new("Edit group description…"));
                            if fresh_activation(ctx,&edit) {action=Action::Edit;}
                            if loaded.snapshot.description.is_some() {
                                let clear=ui.add_enabled(view.armed,egui::Button::new("Remove description…"));
                                if fresh_activation(ctx,&clear) {action=Action::Remove;}
                            }
                        });
                    } else if loaded.snapshot.description_revision.is_some() {
                        ui.weak("This version already has an attempted change in this connection, or its action limit was reached.");
                    }
                }
                Stage::ReviewInvite(loaded) => {
                    ui.strong("Get the existing invite link?");
                    if let Some(subject) = loaded.invite_subject() { ui.label(subject); }
                    ui.label("Anyone who gets the link can try to join, subject to this group’s settings.");
                    ui.weak("Wasabi checks this group and your admin role. Nothing will be sent or reset.");
                    let request = ui.add_enabled(view.armed && self.idle() && loaded.invite_subject().is_some(),
                        egui::Button::new("Get invite link"));
                    if fresh_activation(ctx, &request) { action = Action::RequestInvite; }
                    if ui.button("Back to group info").clicked() { action = Action::Cancel; }
                }
                Stage::ReviewJoinRequests(loaded) => {
                    ui.strong("Load pending join requests?");
                    if let Some(subject) = loaded.snapshot.subject.as_deref() {
                        ui.add(egui::Label::new(subject).selectable(false));
                    }
                    ui.label("Wasabi will check your admin access for this group and load its pending requests from WhatsApp.");
                    ui.weak("Nothing is approved or rejected. The list is temporary and not saved.");
                    let allowed = self.idle() && loaded.join_requests_offer().is_some();
                    if !allowed { ui.weak("This review is no longer current. Close and load group info again."); }
                    let button = ui.add_enabled(view.armed && allowed, egui::Button::new("Load pending requests"));
                    if fresh_activation(ctx, &button) { action = Action::LoadJoinRequests; }
                    if ui.button("Back to group info").clicked() { action = Action::Cancel; }
                }
                Stage::JoinRequestResult(_, result) => {
                    result.show(ui);
                    if ui.button("Back to group info").clicked() { action = Action::Cancel; }
                }
                Stage::InviteResult(_, status) => {
                    match status {
                        Invitation::Ready { link, shown } => {
                            ui.strong("Existing invite link");
                            ui.weak("Anyone who gets this link can try to join. Copying it does not send an invitation.");
                            if let Some(remaining) = boot_ns().and_then(|now| link.until_ns.checked_sub(now))
                                .filter(|remaining| (1..=INVITE_PREVIEW_NS).contains(remaining))
                            {
                                ctx.request_repaint_after(Duration::from_nanos(remaining));
                            }
                            if *shown && link.live() {
                                let url = format!("{INVITE_URL_PREFIX}{}", link.code);
                                ui.add(egui::Label::new(url).selectable(false));
                            } else {
                                let show = ui.add_enabled(view.armed && link.live(), egui::Button::new("Show link"));
                                if fresh_activation(ctx, &show) { action = Action::ShowInvite; }
                            }
                            let copy = ui.add_enabled(view.armed && link.live(), egui::Button::new("Copy invite link"));
                            if fresh_activation(ctx, &copy) { action = Action::CopyInvite; }
                        }
                        Invitation::Copied => { ui.weak("Invite link copied. Nothing was sent."); }
                        Invitation::Expired => { ui.weak("The local preview expired. Return to group info to request the link again."); }
                        Invitation::Unavailable => { ui.weak("Couldn’t verify an existing invite link for this exact group."); }
                    }
                    if ui.button("Back to group info").clicked() { action = Action::Cancel; }
                }
                Stage::Edit(loaded,body)=>{
                    ui.label("Proposed description");
                    ui.add(egui::TextEdit::multiline(body)
                        .id(editor).desired_rows(4).desired_width(420.0).char_limit(MAX_GROUP_DESCRIPTION));
                    let text=body.trim();
                    ui.weak(format!("{} / {} bytes",text.len(),MAX_GROUP_DESCRIPTION));
                    let valid=valid_group_description(text)&&loaded.snapshot.description.as_deref()!=Some(text);
                    if fresh_activation(ctx,&ui.add_enabled(view.armed&&valid,egui::Button::new("Review change…"))) {
                        action=Action::Review;
                    }
                    if ui.button("Cancel edit").clicked(){action=Action::Cancel;}
                }
                Stage::EditName(loaded, name) => {
                    ui.label("Proposed group name");
                    ui.add(egui::TextEdit::singleline(name).id(name_editor)
                        .desired_width(420.).char_limit(MAX_NEW_GROUP_NAME));
                    let proposed=name.trim();
                    ui.weak(format!("{} / {} bytes",proposed.len(),MAX_NEW_GROUP_NAME));
                    let valid=self.name_review(ctx,visit.peer,&loaded.snapshot).is_some()
                        && new_group_name_valid(proposed) && loaded.snapshot.subject.as_deref()!=Some(proposed);
                    if fresh_activation(ctx,&ui.add_enabled(view.armed&&valid,egui::Button::new("Review name…"))) {
                        action=Action::Review;
                    }
                    if ui.button("Cancel edit").clicked(){action=Action::Cancel;}
                }
                Stage::Confirm(loaded,change)=>{
                    let (label, allowed) = if let GroupPropertyChange::SetName { name, until_ns } = change {
                        ui.strong("Change this group’s name on WhatsApp?");
                        ui.label("Last loaded name");
                        if let Some(previous)=loaded.snapshot.subject.as_deref() {ui.label(previous);}
                        ui.label("Proposed name");
                        ui.strong(name.as_str());
                        ui.weak("This changes the name for all members if WhatsApp applies it. Wasabi will recheck your admin access and the loaded name before requesting the change. Other admins can also change the name.");
                        let current=self.name_review(ctx,visit.peer,&loaded.snapshot).is_some_and(|(_, deadline)|deadline==*until_ns);
                        if !current {ui.weak("This review expired. Close and load group info again.");}
                        ("Confirm name on WhatsApp", current)
                    } else if let GroupPropertyChange::SetMemberAdd { mode, until_ns } = change {
                        ui.strong("Change who can add members on WhatsApp?");
                        if let Some(subject) = &loaded.snapshot.subject {
                            ui.add(egui::Label::new(subject).selectable(false));
                        }
                        ui.weak(format!("Saved group #{}", visit.chat));
                        if let Some(status) = loaded.snapshot.member_add {
                            ui.label(format!("Last loaded: {}", member_add_label(status.current)));
                        }
                        ui.strong(format!("Requested: {}", member_add_label(*mode)));
                        ui.weak("This changes who is allowed to add members. It does not add or invite anyone, approve requests, or change posting or editing permissions. Wasabi checks your admin access and the current setting before requesting the change.");
                        let current = self.member_add_review(ctx, visit.peer, &loaded.snapshot)
                            .is_some_and(|(_, deadline, current)| deadline == *until_ns && current != *mode);
                        if !current { ui.weak("This review expired. Close and load group info again."); }
                        ("Confirm who can add members", current)
                    } else if let GroupPropertyChange::SetEditing { admins_only, until_ns } = change {
                        ui.strong("Change who can edit group info on WhatsApp?");
                        if let Some(subject)=&loaded.snapshot.subject {
                            ui.add(egui::Label::new(subject).selectable(false));
                        }
                        ui.label(if loaded.snapshot.admin_editing { "Last loaded: Only admins" }
                            else { "Last loaded: All members" });
                        ui.strong(if *admins_only { "Requested: Only admins" }
                            else { "Requested: All members" });
                        ui.weak("This changes who can edit the group’s info, not who can post. Wasabi checks your admin access and the current setting before requesting the change.");
                        let current=self.editing_review(ctx,visit.peer,&loaded.snapshot).is_some_and(|(_, deadline)|deadline==*until_ns);
                        if !current {ui.weak("This review expired. Close and load group info again.");}
                        (if *admins_only { "Confirm editing: admins only" } else { "Confirm editing: all members" }, current)
                    } else if let GroupPropertyChange::SetPosting { admins_only, .. } = change {
                        ui.strong("Change who can post in this WhatsApp group?");
                        if let Some(subject)=&loaded.snapshot.subject { ui.label(subject); }
                        ui.label(if loaded.snapshot.admin_posting { "Last loaded: Only admins can post" }
                            else { "Last loaded: All members can post" });
                        ui.strong(if *admins_only { "Requested: Only admins can post" }
                            else { "Requested: All members can post" });
                        ui.weak("This affects posting for the whole group. Your current admin access and the saved review are checked before one request.");
                        let current=self.can_change_posting(ctx,visit.peer,&loaded.snapshot);
                        if !current { ui.weak("This review is no longer current. Close and load group info again."); }
                        (if *admins_only { "Confirm admins only" } else { "Confirm all members" }, current)
                    } else {
                        ui.strong(if matches!(change,GroupPropertyChange::ClearDescription) {"Remove description on WhatsApp?"}
                            else {"Change description on WhatsApp?"});
                        ui.weak("WhatsApp must still report the reviewed description and verify your permission. This changes the group for its members.");
                        egui::ScrollArea::vertical().id_salt("linked-description-review").max_height(210.0).show(ui,|ui|{
                            ui.label("Previously loaded");
                            ui.label(loaded.snapshot.description.as_deref().unwrap_or("(No description)"));
                            ui.separator();
                            ui.label("Proposed");
                            match change {
                                GroupPropertyChange::SetDescription(text)=>{ui.label(text.as_str());}
                                GroupPropertyChange::ClearDescription=>{ui.label("(No description)");}
                                GroupPropertyChange::SetPosting { .. } | GroupPropertyChange::SetEditing { .. }
                                    | GroupPropertyChange::SetName { .. }
                                    | GroupPropertyChange::SetMemberAdd { .. }=>{}
                            }
                        });
                        (if matches!(change,GroupPropertyChange::ClearDescription) {"Confirm removal on WhatsApp"}
                            else {"Confirm change on WhatsApp"}, self.can_change(visit.peer,loaded.snapshot.description_revision))
                    };
                    let control=if matches!(change, GroupPropertyChange::SetMemberAdd { .. }) {
                        ui.push_id("confirm-member-add-mode", |ui|
                            ui.add_enabled(view.armed && allowed,egui::Button::new(label))).inner
                    } else {
                        ui.add_enabled(view.armed && allowed,egui::Button::new(label))
                    };
                    if fresh_activation(ctx,&control){action=Action::Confirm;}
                    if ui.button("Cancel change").clicked(){action=Action::Cancel;}
                }
                Stage::ReviewLeave(loaded)=>{
                    ui.strong("Leave this group on WhatsApp?");
                    if let Some(subject)=&loaded.snapshot.subject{ui.label(subject);}
                    ui.label("This asks WhatsApp to remove your account from this group. You may need a new invitation to rejoin.");
                    ui.weak("Your saved messages and drafts stay in Wasabi. The app will not repeat a leave request with an uncertain result.");
                    let confirm=ui.add_enabled(view.armed && loaded.snapshot.leave_revision.is_some()
                        && self.pending_leave.is_none(),egui::Button::new("Confirm leave group"));
                    if fresh_activation(ctx,&confirm){action=Action::ConfirmLeave;}
                    if ui.button("Stay in group").clicked(){action=Action::Cancel;}
                }
                Stage::ReviewMember(loaded,index,change)=>{
                    let (title, consequence, confirm_label) = match change {
                        GroupMemberChange::Promote => (
                            "Make this member a WhatsApp group admin?",
                            "This gives the member admin permissions in this group.",
                            "Confirm make admin"),
                        GroupMemberChange::Demote => (
                            "Dismiss this WhatsApp group admin?",
                            "This removes their admin permissions. They stay in this group.",
                            "Confirm dismiss as admin"),
                        _ => (
                            "Remove this member from the WhatsApp group?",
                            "Wasabi won’t repeat an attempted removal. Your saved messages and drafts stay here.",
                            "Confirm remove member"),
                    };
                    ui.strong(title);
                    if let Some(subject)=&loaded.snapshot.subject {
                        ui.label(subject);
                    }
                    let reviewed = loaded.review_member(*index,*change);
                    if let Some((member,_))=reviewed {
                        ui.strong(&member.label);
                        ui.weak(format!("Saved phone ending {}",member.ending));
                    }
                    ui.label(consequence);
                    ui.weak("Wasabi rechecks the exact member and your admin access before one request to WhatsApp.");
                    if change.is_role() {
                        ui.weak("No automatic retry. Wasabi won’t send another role request for this member after an unconfirmed outcome.");
                    }
                    let current=self.idle() && reviewed.is_some() && loaded.member_live(ctx,worker);
                    if !current {
                        ui.label("This review is no longer current. Close and load group info again.");
                    }
                    let confirm=ui.add_enabled(view.armed && current,egui::Button::new(confirm_label));
                    if fresh_activation(ctx,&confirm) {action=Action::ConfirmMember;}
                    if ui.button("Cancel change").clicked() {action=Action::Cancel;}
                }
                Stage::ChooseAdd(loaded,picker)=>{
                    ui.heading("Add a saved contact");
                    let current=loaded.member_live(ctx,worker);
                    if !current {ui.label("This review expired or the saved contacts changed. Close and load group info again.");}
                    if let Some(index)=picker.show(ui,contact_filter,current && view.armed) {
                        action=Action::PickAdd(index);
                    }
                    if ui.button("Cancel selection").clicked(){action=Action::Cancel;}
                }
                Stage::ReviewAdd(loaded,picker,index)=>{
                    ui.strong("Add this saved contact to the WhatsApp group?");
                    if let Some(subject)=&loaded.snapshot.subject {
                        ui.label(subject);
                    }
                    if let Some(member)=picker.member(*index) {
                        ui.strong(&member.label);
                        ui.weak(format!("Saved phone ending {}",member.ending));
                    }
                    ui.label("Wasabi rechecks this contact, your admin access and the group roster before making one request.");
                    ui.weak("Wasabi won’t send an invitation or retry the request.");
                    let current=self.idle() && loaded.addition().is_some()
                        && picker.member(*index).is_some() && loaded.member_live(ctx,worker);
                    if !current {
                        ui.label("This review is no longer current. Close and load group info again.");
                    }
                    let confirm=ui.add_enabled(view.armed && current,egui::Button::new("Confirm add member"));
                    if fresh_activation(ctx,&confirm){action=Action::ConfirmAdd;}
                    if ui.button("Change selected contact").clicked(){action=Action::BackAdd;}
                    if ui.button("Cancel add").clicked(){action=Action::Cancel;}
                }
                Stage::MemberResult(change,outcome)=>{
                    ui.label(member_result(*change,*outcome));
                    ui.weak("No saved messages or drafts changed. To see the current roster, load group info again.");
                }
                Stage::LeaveResult(outcome)=>{
                    match outcome{
                        GroupLeaveOutcome::NotStarted=>{
                            ui.label("The leave request was not started. Couldn’t verify the exact group and safely reserve the action.");
                        }
                        GroupLeaveOutcome::Acknowledged=>{
                            ui.label("WhatsApp acknowledged the request. Wasabi hasn’t observed a membership removal.");
                        }
                        GroupLeaveOutcome::ObservedRemoved(at)=>{
                            if let Ok(time)=jiff::Timestamp::from_millisecond(*at){
                                ui.label(format!("WhatsApp reported this account’s removal from the group at {time} (UTC)."));
                            }else{
                                ui.label("WhatsApp reported this account’s removal from the group.");
                            }
                        }
                        GroupLeaveOutcome::Unknown=>{
                            ui.label("Couldn’t confirm the outcome. Wasabi won’t replay the leave request. Check the group in WhatsApp.");
                        }
                    }
                    ui.weak("Saved messages and drafts were not deleted.");
                }
                Stage::PropertyResult(outcome,kind)=>{
                    ui.label(match kind { GroupPropertyKind::Name => match outcome {
                        GroupPropertyOutcome::NotStarted=>"The name change wasn’t sent. Couldn’t verify the current group, your admin access, or the review.",
                        GroupPropertyOutcome::Acknowledged=>"WhatsApp acknowledged the request. The displayed name changes only when the current name is observed.",
                        GroupPropertyOutcome::ChangedElsewhere=>"The name or admin authority changed after review. No name change was requested. Load group info again.",
                        GroupPropertyOutcome::Unknown=>"Couldn’t confirm what happened to the name change. Wasabi won’t repeat it. Check the group in WhatsApp.",
                    }, GroupPropertyKind::Posting => match outcome {
                        GroupPropertyOutcome::NotStarted=>"The posting request wasn’t sent. The reviewed group or your current permission could not be verified.",
                        GroupPropertyOutcome::Acknowledged=>"WhatsApp acknowledged the posting request. Close and load group info again to see who can post now.",
                        GroupPropertyOutcome::ChangedElsewhere=>"The posting settings or group authority changed after review. Nothing was applied.",
                        GroupPropertyOutcome::Unknown=>"Couldn’t confirm who can post. Wasabi won’t retry. Check this group in WhatsApp.",
                    }, GroupPropertyKind::Editing => match outcome {
                        GroupPropertyOutcome::NotStarted=>"The editing-permission request wasn’t sent. The current group, your admin access, or the review couldn’t be verified.",
                        GroupPropertyOutcome::Acknowledged=>"WhatsApp acknowledged the request. Close and load group info again to see the current editing permission.",
                        GroupPropertyOutcome::ChangedElsewhere=>"The group or its editing permission changed after review. No change was requested.",
                        GroupPropertyOutcome::Unknown=>"Couldn’t confirm the editing-permission change. Wasabi won’t repeat it. Check the group in WhatsApp.",
                    }, GroupPropertyKind::MemberAdd => match outcome {
                        GroupPropertyOutcome::NotStarted=>"The request wasn’t sent. Wasabi couldn’t verify the group, your admin access, or the reviewed setting.",
                        GroupPropertyOutcome::Acknowledged=>"WhatsApp acknowledged the request. Load Group Info again to check who can add members now.",
                        GroupPropertyOutcome::ChangedElsewhere=>"The saved review no longer matches the group. No change was requested. Load Group Info again.",
                        GroupPropertyOutcome::Unknown=>"Couldn’t confirm who can add members. Wasabi won’t repeat the request. Check Group Info in WhatsApp.",
                    }, GroupPropertyKind::Description => match outcome {
                        GroupPropertyOutcome::NotStarted=>"The change wasn’t sent because the group, permission, or connection couldn’t be verified.",
                        GroupPropertyOutcome::Acknowledged=>"WhatsApp acknowledged the request. To see the current description, close and load group info again.",
                        GroupPropertyOutcome::ChangedElsewhere=>"The description changed after your review. Nothing was reapplied. Load group info again before editing.",
                        GroupPropertyOutcome::Unknown=>"Couldn’t confirm whether WhatsApp changed the description. Nothing will be retried. Close and check group info before deciding what to do.",
                    } });
                }
                Stage::Unavailable=>{ui.label("Couldn’t verify current membership or load details for this exact group.");}
            }
            (ui.button("Close").clicked(),action)
        });
        if dialog.should_close() || dialog.inner.0 {
            self.clear_editor();
            return;
        }
        let action = dialog.inner.1;
        if !matches!(action, Action::None) {
            view.armed = false;
            ctx.request_repaint();
        }
        view.stage = match (action, view.stage) {
            (Action::Load, Stage::Review) => {
                match durable.reviewed_group_route(visit.chat, visit.account, visit.peer) {
                    Ok(ticket) => Stage::Authorize(ticket),
                    Err(_) => Stage::Unavailable,
                }
            }
            (_, Stage::Authorize(ticket)) => match ticket.poll() {
                None => Stage::Authorize(ticket),
                Some(Ok(target))
                    if target.peer == visit.peer
                        && self.pending.is_none()
                        && visit.current(ctx, model, durable, worker) =>
                {
                    match worker.read_group_info(target) {
                        Some(sequence) => {
                            self.pending = Some((visit, sequence));
                            Stage::Waiting
                        }
                        None => Stage::Unavailable,
                    }
                }
                _ => Stage::Unavailable,
            },
            (_, Stage::Names(snapshot, ticket)) => match ticket.poll() {
                None => Stage::Names(snapshot, ticket),
                Some(result) => Stage::Show(Loaded::new(snapshot, result.unwrap_or_default())),
            },
            (Action::ViewMentions, Stage::Show(loaded)) => {
                if let Some(route) = mentions_route {
                    view.armed = false;
                    Stage::Mentions(loaded, mentions::Page::open(ctx, durable, route))
                } else {
                    Stage::Show(loaded)
                }
            }
            (Action::Mention(mentions::Action::Details), Stage::Mentions(loaded, _)) => {
                view.armed = false;
                Stage::Show(loaded)
            }
            (Action::Mention(action), Stage::Mentions(loaded, mut page)) => {
                if mentions_ready {
                    page.navigate(ctx, durable, action);
                }
                Stage::Mentions(loaded, page)
            }
            (Action::ReviewInvite, Stage::Show(loaded)) => Stage::ReviewInvite(loaded),
            (Action::RequestInvite, Stage::ReviewInvite(loaded)) => {
                if self.idle()
                    && loaded.invite_subject().is_some()
                    && let Ok(ticket) =
                        durable.reviewed_group_route(visit.chat, visit.account, visit.peer)
                {
                    Stage::AuthorizeInvite(loaded, ticket)
                } else {
                    Stage::InviteResult(loaded, Invitation::Unavailable)
                }
            }
            (_, Stage::AuthorizeInvite(loaded, ticket)) => match ticket.poll() {
                None => Stage::AuthorizeInvite(loaded, ticket),
                Some(Ok(target))
                    if target.peer == visit.peer
                        && self.idle()
                        && visit.current(ctx, model, durable, worker) =>
                {
                    if let Some(sequence) = loaded.invite_subject().and_then(|subject| {
                        worker.read_group_invite(visit.account, target, subject.to_owned())
                    }) {
                        self.pending_invite = Some((visit, sequence));
                        Stage::WaitingInvite(loaded)
                    } else {
                        Stage::InviteResult(loaded, Invitation::Unavailable)
                    }
                }
                _ => Stage::InviteResult(loaded, Invitation::Unavailable),
            },
            (Action::ReviewJoinRequests, Stage::Show(loaded)) => {
                if self.idle() && loaded.join_requests_offer().is_some() {
                    Stage::ReviewJoinRequests(loaded)
                } else {
                    Stage::Show(loaded)
                }
            }
            (Action::LoadJoinRequests, Stage::ReviewJoinRequests(loaded)) => {
                if self.idle()
                    && loaded.join_requests_offer().is_some()
                    && let Ok(ticket) =
                        durable.reviewed_group_route(visit.chat, visit.account, visit.peer)
                {
                    Stage::AuthorizeJoinRequests(loaded, ticket)
                } else {
                    Stage::JoinRequestResult(loaded, JoinRequestsView::Unavailable)
                }
            }
            (_, Stage::AuthorizeJoinRequests(loaded, ticket)) => match ticket.poll() {
                None => Stage::AuthorizeJoinRequests(loaded, ticket),
                Some(Ok(target))
                    if target.peer == visit.peer
                        && self.idle()
                        && visit.current(ctx, model, durable, worker) =>
                {
                    if let Some(sequence) = loaded.join_requests_offer().and_then(|offer| {
                        worker.read_group_join_requests(visit.account, target, offer)
                    }) {
                        self.pending_join_requests = Some((visit, sequence));
                        Stage::WaitingJoinRequests(loaded)
                    } else {
                        Stage::JoinRequestResult(loaded, JoinRequestsView::Unavailable)
                    }
                }
                _ => Stage::JoinRequestResult(loaded, JoinRequestsView::Unavailable),
            },
            (_, Stage::JoinRequestNames(loaded, names)) => match names.poll() {
                None => Stage::JoinRequestNames(loaded, names),
                Some(result) => Stage::JoinRequestResult(loaded, result),
            },
            (Action::ShowInvite, Stage::InviteResult(loaded, Invitation::Ready { link, .. })) => {
                if visit.current(ctx, model, durable, worker) && link.live() {
                    Stage::InviteResult(loaded, Invitation::Ready { link, shown: true })
                } else {
                    Stage::InviteResult(loaded, Invitation::Expired)
                }
            }
            (Action::CopyInvite, Stage::InviteResult(loaded, Invitation::Ready { link, .. })) => {
                let result = if visit.current(ctx, model, durable, worker)
                    && link.live()
                    && valid_invite_code(&link.code)
                {
                    ctx.copy_text(format!("{INVITE_URL_PREFIX}{}", link.code));
                    Invitation::Copied
                } else {
                    Invitation::Expired
                };
                Stage::InviteResult(loaded, result)
            }
            (Action::Edit, Stage::Show(loaded)) => {
                self.clear_editor();
                self.editor = Some((ctx.clone(), editor));
                let text = loaded.snapshot.description.clone().unwrap_or_default();
                Stage::Edit(loaded, text)
            }
            (Action::Remove, Stage::Show(loaded)) => {
                Stage::Confirm(loaded, GroupPropertyChange::ClearDescription)
            }
            (Action::EditName, Stage::Show(loaded)) => {
                if self
                    .name_review(ctx, visit.peer, &loaded.snapshot)
                    .is_some()
                    && let Some(text) = loaded.snapshot.subject.clone()
                {
                    self.clear_editor();
                    self.editor = Some((ctx.clone(), name_editor));
                    Stage::EditName(loaded, text)
                } else {
                    Stage::Show(loaded)
                }
            }
            (Action::ReviewEditing, Stage::Show(loaded)) => {
                if let Some((_, until_ns)) = self.editing_review(ctx, visit.peer, &loaded.snapshot)
                {
                    let admins_only = !loaded.snapshot.admin_editing;
                    Stage::Confirm(
                        loaded,
                        GroupPropertyChange::SetEditing {
                            admins_only,
                            until_ns,
                        },
                    )
                } else {
                    Stage::Show(loaded)
                }
            }
            (Action::ReviewMemberAddMode, Stage::Show(loaded)) => {
                if let Some((_, until_ns, current)) =
                    self.member_add_review(ctx, visit.peer, &loaded.snapshot)
                {
                    let mode = match current {
                        GroupMemberAddMode::AdminsOnly => GroupMemberAddMode::AllMembers,
                        GroupMemberAddMode::AllMembers => GroupMemberAddMode::AdminsOnly,
                    };
                    Stage::Confirm(loaded, GroupPropertyChange::SetMemberAdd { mode, until_ns })
                } else {
                    Stage::Show(loaded)
                }
            }
            (Action::ReviewPosting, Stage::Show(loaded)) => {
                if let Some(until_ns) = loaded.snapshot.posting_until_ns
                    && self.can_change_posting(ctx, visit.peer, &loaded.snapshot)
                {
                    let admins_only = !loaded.snapshot.admin_posting;
                    Stage::Confirm(
                        loaded,
                        GroupPropertyChange::SetPosting {
                            admins_only,
                            until_ns,
                        },
                    )
                } else {
                    Stage::Show(loaded)
                }
            }
            (
                Action::Cancel,
                Stage::Edit(loaded, _)
                | Stage::EditName(loaded, _)
                | Stage::ReviewInvite(loaded)
                | Stage::InviteResult(loaded, _)
                | Stage::ReviewJoinRequests(loaded)
                | Stage::JoinRequestResult(loaded, _)
                | Stage::Confirm(loaded, _)
                | Stage::ReviewLeave(loaded)
                | Stage::ReviewMember(loaded, _, _)
                | Stage::ChooseAdd(loaded, _)
                | Stage::ReviewAdd(loaded, _, _),
            ) => {
                self.clear_editor();
                Stage::Show(loaded)
            }
            (Action::PickMember(index, change), Stage::Show(loaded)) => {
                Stage::ReviewMember(loaded, index, change)
            }
            (Action::ConfirmMember, Stage::ReviewMember(loaded, index, change)) => self
                .authorize_member(
                    durable,
                    worker,
                    visit,
                    change,
                    loaded.review_member(index, change),
                ),
            (Action::OpenAdd, Stage::Show(loaded)) => {
                if let Ok(ticket) = durable.whatsapp_directory(visit.account) {
                    Stage::AddDirectory(loaded, ticket)
                } else {
                    Stage::MemberResult(GroupMemberChange::Add, GroupMemberOutcome::NotStarted)
                }
            }
            (_, Stage::AddDirectory(loaded, ticket)) => match ticket.poll() {
                None => Stage::AddDirectory(loaded, ticket),
                Some(Ok(directory)) if loaded.member_live(ctx, worker) => {
                    if let Some(picker) = Picker::new(directory, &loaded.snapshot.roster) {
                        self.clear_editor();
                        self.editor = Some((ctx.clone(), contact_filter));
                        Stage::ChooseAdd(loaded, picker)
                    } else {
                        Stage::MemberResult(GroupMemberChange::Add, GroupMemberOutcome::NotStarted)
                    }
                }
                _ => Stage::MemberResult(GroupMemberChange::Add, GroupMemberOutcome::NotStarted),
            },
            (Action::PickAdd(index), Stage::ChooseAdd(loaded, picker)) => {
                self.clear_editor();
                Stage::ReviewAdd(loaded, picker, index)
            }
            (Action::BackAdd, Stage::ReviewAdd(loaded, picker, _)) => {
                self.clear_editor();
                self.editor = Some((ctx.clone(), contact_filter));
                Stage::ChooseAdd(loaded, picker)
            }
            (Action::ConfirmAdd, Stage::ReviewAdd(loaded, picker, index)) => self.authorize_member(
                durable,
                worker,
                visit,
                GroupMemberChange::Add,
                picker.member(index).zip(loaded.addition()),
            ),
            (_, Stage::AuthorizeMember(review, ticket)) => match ticket.poll() {
                None => Stage::AuthorizeMember(review, ticket),
                Some(Ok(target))
                    if target.group.peer == visit.peer
                        && self.idle()
                        && visit.current(ctx, model, durable, worker) =>
                {
                    if let Some(sequence) = worker.change_group_member(
                        visit.account,
                        target,
                        review.change,
                        review.proof,
                        review.until_ns,
                    ) {
                        self.pending_member_action = Some((visit, sequence, review.change));
                        Stage::WaitingMember
                    } else {
                        Stage::MemberResult(review.change, GroupMemberOutcome::NotStarted)
                    }
                }
                _ => Stage::MemberResult(review.change, GroupMemberOutcome::NotStarted),
            },
            (Action::ReviewLeave, Stage::Show(loaded)) => Stage::ReviewLeave(loaded),
            (Action::ConfirmLeave, Stage::ReviewLeave(loaded)) => {
                if let Some(revision) = loaded.snapshot.leave_revision
                    && let Ok(ticket) =
                        durable.reviewed_group_route(visit.chat, visit.account, visit.peer)
                {
                    Stage::AuthorizeLeave(revision, ticket)
                } else {
                    Stage::LeaveResult(GroupLeaveOutcome::NotStarted)
                }
            }
            (_, Stage::AuthorizeLeave(revision, ticket)) => match ticket.poll() {
                None => Stage::AuthorizeLeave(revision, ticket),
                Some(Ok(target))
                    if target.peer == visit.peer
                        && self.idle()
                        && visit.current(ctx, model, durable, worker) =>
                {
                    if let Some(sequence) = worker.leave_group(target, revision) {
                        self.pending_leave = Some((visit, sequence));
                        Stage::WaitingLeave
                    } else {
                        Stage::LeaveResult(GroupLeaveOutcome::NotStarted)
                    }
                }
                _ => Stage::LeaveResult(GroupLeaveOutcome::NotStarted),
            },
            (Action::Review, Stage::Edit(loaded, body)) => {
                self.clear_editor();
                Stage::Confirm(
                    loaded,
                    GroupPropertyChange::SetDescription(body.trim().to_owned()),
                )
            }
            (Action::Review, Stage::EditName(loaded, name)) => {
                let proposed = name.trim();
                if let Some((_, until_ns)) = self.name_review(ctx, visit.peer, &loaded.snapshot)
                    && new_group_name_valid(proposed)
                    && loaded.snapshot.subject.as_deref() != Some(proposed)
                {
                    self.clear_editor();
                    Stage::Confirm(
                        loaded,
                        GroupPropertyChange::SetName {
                            name: proposed.to_owned(),
                            until_ns,
                        },
                    )
                } else {
                    Stage::EditName(loaded, name)
                }
            }
            (Action::Confirm, Stage::Confirm(loaded, change)) => {
                let kind = change.kind();
                let revision = match kind {
                    GroupPropertyKind::Posting
                        if self.can_change_posting(ctx, visit.peer, &loaded.snapshot) =>
                    {
                        loaded.snapshot.posting_revision
                    }
                    GroupPropertyKind::Posting => None,
                    GroupPropertyKind::Editing => self
                        .editing_review(ctx, visit.peer, &loaded.snapshot)
                        .filter(|(_, deadline)| change.expires() == Some(*deadline))
                        .map(|(revision, _)| revision),
                    GroupPropertyKind::MemberAdd => self
                        .member_add_review(ctx, visit.peer, &loaded.snapshot)
                        .filter(|(_, deadline, current)| {
                            matches!(&change,
                            GroupPropertyChange::SetMemberAdd { mode, until_ns }
                                if until_ns == deadline && mode != current)
                        })
                        .map(|(revision, _, _)| revision),
                    GroupPropertyKind::Name => self
                        .name_review(ctx, visit.peer, &loaded.snapshot)
                        .filter(|(_, deadline)| change.expires() == Some(*deadline))
                        .map(|(revision, _)| revision),
                    GroupPropertyKind::Description => loaded
                        .snapshot
                        .description_revision
                        .filter(|revision| self.can_change(visit.peer, Some(*revision))),
                };
                match revision.and_then(|revision| {
                    durable
                        .reviewed_group_route(visit.chat, visit.account, visit.peer)
                        .ok()
                        .map(|ticket| (revision, ticket))
                }) {
                    Some((revision, ticket)) => Stage::AuthorizeProperty(revision, change, ticket),
                    None => Stage::PropertyResult(GroupPropertyOutcome::NotStarted, kind),
                }
            }
            (_, Stage::AuthorizeProperty(revision, change, ticket)) => match ticket.poll() {
                None => Stage::AuthorizeProperty(revision, change, ticket),
                Some(Ok(target))
                    if target.peer == visit.peer
                        && self.idle()
                        && self.used_revisions.len() < MAX_PROPERTY_ATTEMPTS
                        && !self.used_revisions.contains(&(visit.peer, revision))
                        && change.expires().is_none_or(member_review_live)
                        && visit.current(ctx, model, durable, worker) =>
                {
                    let kind = change.kind();
                    if let Some(sequence) = worker.change_group_property(target, revision, change) {
                        self.used_revisions.insert((visit.peer, revision));
                        self.pending_property = Some((visit, sequence, kind));
                        Stage::WaitingProperty
                    } else {
                        Stage::PropertyResult(GroupPropertyOutcome::NotStarted, kind)
                    }
                }
                _ => Stage::PropertyResult(GroupPropertyOutcome::NotStarted, change.kind()),
            },
            (_, stage) => stage,
        };
        if !view.armed
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}

fn member_result(change: GroupMemberChange, outcome: GroupMemberOutcome) -> &'static str {
    use GroupMemberOutcome as Outcome;
    match outcome {
        Outcome::Added => "WhatsApp accepted the add request for the selected contact.",
        Outcome::Removed => "WhatsApp reported removing the selected member.",
        Outcome::RoleAcknowledged => {
            "WhatsApp acknowledged the role change for the selected member."
        }
        Outcome::InviteRequired => {
            "WhatsApp requires an invitation for this contact. Wasabi didn’t send one."
        }
        Outcome::Rejected if change == GroupMemberChange::Add => {
            "WhatsApp refused to add this contact."
        }
        Outcome::Rejected if change.is_role() => "WhatsApp refused this member’s role change.",
        Outcome::Rejected => "WhatsApp refused to remove this member.",
        Outcome::AlreadyPresent => {
            "The exact contact was already in the group. No add request was sent."
        }
        Outcome::NotStarted => {
            "The request wasn’t sent. Wasabi couldn’t verify the group, contact, permissions, or attempt."
        }
        Outcome::PreviouslyAttempted if change.is_role() => {
            "This member has an unconfirmed role request. Wasabi won’t repeat or reverse it. Check their role in WhatsApp."
        }
        Outcome::PreviouslyAttempted => {
            "An attempt is already recorded for this contact in this group. Wasabi won’t repeat it."
        }
        Outcome::Unknown => {
            "Couldn’t confirm the outcome. Wasabi won’t retry. Check the roster in WhatsApp."
        }
    }
}

fn roster(
    ui: &mut egui::Ui,
    loaded: &mut Loaded,
    filter_id: Id,
    allow_action: bool,
    armed: bool,
) -> (Option<(usize, GroupMemberChange)>, bool) {
    let snapshot = &loaded.snapshot;
    let mut chosen = None;
    if let Ok(time) = jiff::Timestamp::from_millisecond(snapshot.fetched_ms) {
        ui.weak(format!(
            "Read from WhatsApp at {time} (UTC). Not automatically refreshed."
        ));
    } else {
        ui.weak("Read from WhatsApp. Not automatically refreshed.");
    }
    if let Some(subject) = &snapshot.subject {
        ui.strong(subject);
    }
    if let Some(description) = &snapshot.description {
        ui.label(if snapshot.excerpt {
            "Description excerpt"
        } else {
            "Description"
        });
        egui::ScrollArea::vertical()
            .id_salt("linked-description")
            .max_height(90.0)
            .show(ui, |ui| {
                ui.label(description);
            });
    }
    ui.weak(if snapshot.admin_posting {
        "Only admins can post"
    } else {
        "Members can post"
    });
    if let Some(seconds) = snapshot.disappearing_seconds {
        if seconds == 0 {
            ui.weak("Disappearing messages off");
        } else {
            ui.weak(format!("Disappearing timer: {seconds} seconds"));
        }
    }
    if let Some(reported) = snapshot.reported {
        ui.weak(format!("WhatsApp reports {reported} participants."));
    }
    ui.separator();
    ui.strong(format!("Roster · {} loaded", snapshot.roster.len()));
    if usize::from(snapshot.returned) > snapshot.roster.len() {
        ui.weak(format!(
            "WhatsApp returned {} rows. The visible roster is bounded.",
            snapshot.returned
        ));
    }
    ui.weak("Names appear only when saved in this workspace’s linked contacts.");
    let changed = ui
        .horizontal(|ui| {
            let search = ui.add(
                egui::TextEdit::singleline(&mut loaded.roster_query)
                    .id(filter_id)
                    .hint_text("Search loaded member names")
                    .char_limit(MAX_ROSTER_QUERY_CHARS)
                    .desired_width(310.0),
            );
            if !loaded.roster_query.is_empty() && ui.button("Clear filter").clicked() {
                loaded.roster_query.clear();
                true
            } else {
                search.changed()
            }
        })
        .inner;
    if changed {
        loaded.roster_query.retain(|ch| !ch.is_control() && !matches!(ch,
            '\u{061c}' | '\u{200e}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}'));
    }
    let query = loaded.roster_query.trim().to_lowercase();
    let visible: Vec<_> = snapshot
        .roster
        .iter()
        .enumerate()
        .filter_map(|(index, row)| {
            let known = if row.mine {
                Some("You")
            } else {
                loaded
                    .names
                    .get(index)
                    .and_then(Option::as_ref)
                    .map(|known| known.label.as_str())
            };
            (query.is_empty() || known.is_some_and(|name| name.to_lowercase().contains(&query)))
                .then_some((index, row, known.unwrap_or("Unnamed member")))
        })
        .collect();
    if !query.is_empty() {
        if visible.is_empty() {
            ui.weak("No matching names in this loaded roster.");
        } else {
            ui.weak(format!(
                "{} matching names in this loaded roster.",
                visible.len()
            ));
        }
    }
    let armed = armed && !changed;
    let mut scroll = egui::ScrollArea::vertical()
        .id_salt(("linked-group-roster", filter_id))
        .max_height(230.0);
    if changed {
        scroll = scroll.vertical_scroll_offset(0.0);
    }
    scroll.show(ui, |ui| {
        for (i, member, name) in visible {
            let role = match member.role {
                RosterRole::Member => "Member",
                RosterRole::Admin => "Admin",
                RosterRole::SuperAdmin => "Super admin",
            };
            // Keep the original snapshot index as the widget and review
            // identity even when a filter removes earlier rows.
            ui.push_id(i, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(name);
                    ui.weak(role);
                    if allow_action {
                        let role = GroupMemberChange::for_role(member.role).and_then(|change| {
                            loaded
                                .review_member(i, change)
                                .map(|(saved, _)| (saved, change))
                        });
                        let removal = loaded.review_member(i, GroupMemberChange::Remove);
                        if let Some(saved) = role
                            .map(|(saved, _)| saved)
                            .or_else(|| removal.map(|(saved, _)| saved))
                        {
                            ui.weak(format!("Ending {}", saved.ending));
                        }
                        if let Some((_, change)) = role {
                            let label = if change == GroupMemberChange::Promote {
                                "Make admin…"
                            } else {
                                "Dismiss as admin…"
                            };
                            let button = ui.add_enabled(armed, egui::Button::new(label));
                            if fresh_activation(ui.ctx(), &button) && chosen.is_none() {
                                chosen = Some((i, change));
                            }
                        }
                        if removal.is_some() {
                            let button = ui.add_enabled(armed, egui::Button::new("Remove member…"));
                            if fresh_activation(ui.ctx(), &button) && chosen.is_none() {
                                chosen = Some((i, GroupMemberChange::Remove));
                            }
                        }
                    }
                })
            });
        }
    });
    if snapshot
        .roster
        .iter()
        .any(|member| member.mine && member.role.can_edit_group())
    {
        ui.weak("You’re an admin in the roster WhatsApp returned.");
    }
    (chosen, changed)
}
