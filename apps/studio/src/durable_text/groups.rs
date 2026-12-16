//! The SQLite preview's real local group flow; account invites and remote
//! membership do not exist here. Widgets consume authoritative worker reads.
use std::{collections::BTreeSet, num::NonZeroU64, time::Duration};

use eframe::egui::{self, Context, Key, Modifiers, RichText, Ui};
use wasabi_backend::{
    application::{
        Error, FixtureGroupApplicationError as AppError, FixtureGroupTicket, LocalApplication,
        Ticket,
    },
    groups::{
        FixtureActorId, FixtureGroup, FixtureGroupChange as Change, FixtureGroupError,
        FixtureGroupRevision, FixtureGroupUpdate, FixtureRole,
    },
    inbox_state::{ChatSummary, ConversationKind, Cursor, Filter, Page, Preferences},
};

use super::{Chat, DurableText, Model};
use crate::shell;
use polls::Polls;

mod info;
mod polls;

const GROUP_PAGE: usize = 48;
const MODAL: &str = "sqlite-local-group-manager";
const LOCAL_ABOUT: &str = "SQLite fixture group · No invitations";

fn viewer() -> FixtureActorId {
    FixtureActorId::new(1).expect("fixture owner slot is nonzero")
}

#[derive(Clone, Copy)]
enum Screen {
    List,
    Create,
    Roster(u64),
    Polls(u64),
    Info(u64),
}

#[derive(Clone, Copy)]
struct Intent {
    revision: FixtureGroupRevision,
    change: Change,
    label: &'static str,
}

type GroupResult<T> = Result<T, AppError>;
type ReadPlan = (u64, &'static str);

enum Pending {
    Create(FixtureGroupTicket<FixtureGroupRevision>),
    Read(ReadPlan, FixtureGroupTicket<FixtureGroup>),
    Update(u64, FixtureGroupTicket<FixtureGroupUpdate>),
}

enum Completion {
    Create(GroupResult<FixtureGroupRevision>),
    Read(ReadPlan, GroupResult<FixtureGroup>),
    Update(u64, GroupResult<FixtureGroupUpdate>),
}

#[derive(Default)]
pub(super) struct Groups {
    screen: Option<Screen>,
    name: String,
    slot: String,
    focus_name: bool,
    selected_member: Option<FixtureActorId>,
    intent: Option<Intent>,
    pending: Option<Pending>,
    queued_read: Option<ReadPlan>,
    roster: Option<FixtureGroup>,
    page: Option<Ticket<Page>>,
    next: Option<Cursor>,
    notice: Option<&'static str>,
    recovery_needed: bool,
    started_history: BTreeSet<u64>,
    have_history: BTreeSet<u64>,
    polls: Polls,
    info: info::Editor,
    info_titles: info::Titles,
}

fn group_error(error: &AppError) -> &'static str {
    match error {
        AppError::Worker(Error::QueueFull) => "The local queue is full. Nothing was submitted.",
        AppError::Worker(_) => {
            "Could not verify the result. Reopen the preview and check saved groups."
        }
        AppError::Fixture(FixtureGroupError::NotAccessible) => {
            "This fixture slot cannot access the roster."
        }
        AppError::Fixture(FixtureGroupError::Forbidden) => {
            "This fixture slot cannot change that role or membership."
        }
        AppError::Fixture(FixtureGroupError::LastOwner) => {
            "The group must retain at least one owner."
        }
        AppError::Fixture(FixtureGroupError::GroupFull) => "This local group is full.",
        AppError::Fixture(FixtureGroupError::InvalidLabel) => {
            "Use a nonempty group name of at most 160 bytes."
        }
        _ => "The local Group operation could not be saved. Check the roster before retrying.",
    }
}

impl Groups {
    fn busy(&self) -> bool {
        self.pending.is_some() || self.queued_read.is_some()
    }

    pub(super) fn writing(&self) -> bool {
        matches!(
            self.pending,
            Some(Pending::Create(_) | Pending::Update(_, _))
        ) || self.polls.writing()
            || self.info.writing()
    }

    fn select(&mut self, id: u64) {
        self.screen = Some(Screen::Roster(id));
        self.roster = None;
        self.selected_member = None;
        self.intent = None;
        self.slot.clear();
        self.notice = Some("Reading the saved roster…");
        self.queued_read = Some((id, "Roster loaded."));
    }

    fn queue_page(&mut self, app: &LocalApplication, after: Option<Cursor>) {
        if self.page.is_some() {
            return;
        }
        match app.inbox_page(Filter::Groups, after, GROUP_PAGE) {
            Ok(ticket) => self.page = Some(ticket),
            Err(Error::QueueFull) => {
                self.notice = Some("The local queue is full. Try refreshing groups again.")
            }
            Err(_) => {
                self.notice = Some(
                    "Saved groups could not be read. Reopen the preview to check the database.",
                )
            }
        }
    }

    fn submit_create(&mut self, app: &LocalApplication) {
        if self.busy() || self.recovery_needed {
            return;
        }
        match app.create_allocated_fixture_group(self.name.trim(), viewer()) {
            Ok(ticket) => {
                self.pending = Some(Pending::Create(ticket));
                self.notice = Some("Creating the local group…");
            }
            Err(error) => self.notice = Some(group_error(&error)),
        }
    }

    fn submit_change(&mut self, app: &LocalApplication, action: Intent) {
        if self.busy() {
            return;
        }
        let id = action.revision.conversation() as u64;
        if !matches!(self.screen, Some(Screen::Roster(current)) if current == id) {
            return;
        }
        match app.change_fixture_group(viewer(), action.revision, action.change) {
            Ok(ticket) => {
                self.pending = Some(Pending::Update(id, ticket));
                self.notice = Some("Saving the roster locally…");
            }
            Err(error) => self.notice = Some(group_error(&error)),
        }
    }

    fn take_completion(&mut self) -> Option<Completion> {
        let ready = match self.pending.as_ref()? {
            Pending::Create(ticket) => Completion::Create(ticket.poll()?),
            Pending::Read(plan, ticket) => Completion::Read(*plan, ticket.poll()?),
            Pending::Update(chat, ticket) => Completion::Update(*chat, ticket.poll()?),
        };
        self.pending = None;
        Some(ready)
    }

    fn poll(&mut self, app: &LocalApplication) -> (Option<FixtureGroup>, Option<Page>, bool) {
        let mut authoritative = None;
        if let Some(ready) = self.take_completion() {
            match ready {
                Completion::Create(Ok(revision)) => {
                    let id = revision.conversation() as u64;
                    self.name.clear();
                    self.notice = Some("Group saved. Loading its roster…");
                    self.queued_read = Some((id, "Local group created."));
                    if self.screen.is_some() {
                        self.screen = Some(Screen::Roster(id));
                    }
                    // The feed is authoritative even if the owner read fails.
                    self.queue_page(app, None);
                }
                Completion::Create(Err(error)) => {
                    self.notice = Some(group_error(&error));
                    if matches!(
                        error,
                        AppError::Worker(_) | AppError::Fixture(FixtureGroupError::Storage)
                    ) {
                        self.recovery_needed = true;
                        self.notice =
                            Some("Could not verify creation. Check saved groups before retrying.");
                        self.page = None;
                        self.queued_read = None;
                        self.queue_page(app, None);
                    }
                }
                Completion::Read((chat, message), Ok(roster)) => {
                    if matches!(self.screen, Some(Screen::Roster(id)) if id == chat) {
                        self.selected_member = None;
                        self.intent = None;
                        self.notice = Some(message);
                    }
                    authoritative = Some(roster);
                }
                Completion::Read(_, Err(error)) => {
                    self.roster = None;
                    self.notice = Some(group_error(&error));
                }
                Completion::Update(chat, result) => {
                    let message = match result {
                        Ok(FixtureGroupUpdate::Applied(_)) => "Roster saved locally.",
                        Ok(FixtureGroupUpdate::Unchanged(_)) => {
                            "The roster already matched that change."
                        }
                        Err(AppError::Fixture(FixtureGroupError::StaleRevision)) => {
                            "The roster changed elsewhere. Review the updated roster before trying again."
                        }
                        Err(error) => group_error(&error),
                    };
                    self.roster = None;
                    self.notice = Some(message);
                    self.queued_read = Some((chat, message));
                }
            }
        }
        if let Some(plan) = self.queued_read
            && self.pending.is_none()
        {
            match app.fixture_group(plan.0 as i64, viewer()) {
                Ok(ticket) => {
                    self.queued_read = None;
                    self.pending = Some(Pending::Read(plan, ticket));
                }
                Err(AppError::Worker(Error::QueueFull)) => {}
                Err(error) => {
                    self.queued_read = None;
                    self.roster = None;
                    self.notice = Some(group_error(&error));
                }
            }
        }
        let mut page = None;
        if let Some(result) = self.page.as_ref().and_then(Ticket::poll) {
            self.page = None;
            match result {
                Ok(result) => {
                    self.next = result.next;
                    if self.recovery_needed {
                        self.recovery_needed = false;
                        self.notice = Some(
                            "Saved groups refreshed. Check whether the group was created before retrying.",
                        );
                    }
                    page = Some(result);
                }
                Err(_) => {
                    self.notice = Some(
                        "Could not refresh saved groups. Reopen before retrying an uncertain create.",
                    )
                }
            }
        }
        let pending = self.busy() || self.page.is_some();
        (authoritative, page, pending)
    }

    fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        model: &Model,
        unavailable: bool,
        info_owner: Option<info::Owner>,
        local: impl Fn(u64) -> bool,
    ) -> Option<u64> {
        let screen = self.screen?;
        // A close/Escape in this subview wins before widget dispatch and
        // before any ready Info ticket can repaint.
        if let Screen::Info(group) = screen {
            info::isolate_activation_repeats(ctx);
            if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
                self.info.close(ctx);
                self.screen = Some(Screen::Roster(group));
                return None;
            }
        }
        let p = shell::palette(model.dark);
        let width = (ctx.screen_rect().width() - 64.0).clamp(260.0, 474.0);
        let ideal_height = match screen {
            Screen::List => 274.0,
            Screen::Create => 217.0,
            Screen::Roster(_) | Screen::Polls(_) | Screen::Info(_) => 342.0,
        };
        let height = (ctx.screen_rect().height() - 176.0).clamp(160.0, ideal_height);
        let modal_id = egui::Id::new(MODAL);
        let top = ((ctx.screen_rect().height() - 475.0) * 0.5).max(20.0);
        let modal = egui::Modal::new(modal_id)
            .area(
                egui::Modal::default_area(modal_id)
                    .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, top)),
            )
            .frame(
                egui::Frame::popup(&ctx.style())
                    .fill(p.surface)
                    .corner_radius(12)
                    .inner_margin(egui::Margin::same(20))
                    .stroke(egui::Stroke::new(1.0_f32, p.stroke)),
            )
            .backdrop_color(egui::Color32::from_black_alpha(if model.dark {
                130
            } else {
                71
            }));
        let escape = !matches!(screen, Screen::Info(_))
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
        let focus_name = matches!(screen, Screen::Create) && std::mem::take(&mut self.focus_name);
        let mut opening = None;
        modal.show(ctx, |ui| {
            ui.set_width(width);
            let spacing = ui.spacing_mut();
            spacing.item_spacing = egui::vec2(8.0, 9.0);
            spacing.button_padding = egui::vec2(9.0, 4.0);
            spacing.interact_size.y = 26.0;
            let visuals = ui.visuals_mut();
            visuals.widgets.inactive.weak_bg_fill = p.hover;
            visuals.widgets.inactive.bg_stroke = egui::Stroke::NONE;
            visuals.widgets.hovered.bg_stroke = egui::Stroke::new(1.0_f32, p.stroke);
            visuals.widgets.active.bg_stroke = egui::Stroke::new(1.0_f32, p.accent);
            visuals.widgets.active.weak_bg_fill = p.tint;
            visuals.widgets.open.weak_bg_fill = p.tint;
            for state in [
                &mut visuals.widgets.inactive,
                &mut visuals.widgets.hovered,
                &mut visuals.widgets.active,
                &mut visuals.widgets.open,
            ] {
                state.corner_radius = egui::CornerRadius::same(8);
                state.fg_stroke.color = p.ink;
            }
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new("Local groups")
                        .color(p.ink)
                        .size(20.0)
                        .strong(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let close = ui.button("Close");
                    let close_requested = if matches!(screen, Screen::Info(_)) {
                        info::activated(close, self.info.native_activation(ctx))
                    } else {
                        close.clicked() || escape
                    };
                    if close_requested {
                        self.screen = None;
                        self.intent = None;
                        self.info.close(ctx);
                    }
                });
            });
            if matches!(screen, Screen::Info(_)) && self.screen.is_none() {
                return;
            }
            ui.label(
                RichText::new("Fixture members only. No invitations or live accounts.")
                    .size(12.5)
                    .color(p.muted),
            );
            ui.separator();
            let enabled = !self.busy() && !unavailable;
            egui::ScrollArea::vertical()
                .id_salt((
                    MODAL,
                    match screen {
                        Screen::List => ("list", 0),
                        Screen::Create => ("create", 0),
                        Screen::Roster(id) => ("roster", id as i64),
                        Screen::Polls(_) => self.polls.layout_token(),
                        Screen::Info(id) => ("group-info", id as i64),
                    },
                ))
                .max_height(height)
                .min_scrolled_height(height)
                .auto_shrink([false, false])
                .show(ui, |ui| match screen {
                    Screen::List => self.show_list(app, ui, model, enabled, &local),
                    Screen::Create => self.show_create(app, ui, enabled, &p),
                    Screen::Roster(id) => {
                        opening = self.show_roster(ui, id, enabled, &p, info_owner.is_some());
                    }
                    Screen::Polls(id) => {
                        if self.polls.show_body(ui, &p, !unavailable) {
                            self.select(id);
                        }
                    }
                    Screen::Info(id) => {
                        if self.info.show(app, ui, viewer()) {
                            self.screen = Some(Screen::Roster(id));
                        }
                    }
                });
            if matches!(self.screen, Some(Screen::Roster(_))) {
                self.show_intent(app, ui, enabled, &p);
            }
            if matches!(screen, Screen::Polls(_)) {
                self.polls.show_footer(app, ui, &p, !unavailable);
            } else if let Some(notice) = self.notice {
                ui.separator();
                ui.label(RichText::new(notice).size(12.5).color(p.muted));
            }
        });
        if matches!(screen, Screen::Roster(_))
            && let Some(Screen::Info(group)) = self.screen
        {
            let opened = info_owner
                .is_some_and(|owner| self.info.open(app, ctx, owner, group as i64, viewer()));
            if !opened {
                self.screen = Some(Screen::Roster(group));
            }
        }
        if focus_name && self.screen.is_some() {
            ctx.memory_mut(|memory| memory.request_focus(egui::Id::new((MODAL, "group-name"))));
            ctx.request_repaint();
        }
        if opening.is_some() {
            self.screen = None;
        }
        opening
    }

    fn show_list(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        model: &Model,
        enabled: bool,
        local: &impl Fn(u64) -> bool,
    ) {
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    enabled && !self.recovery_needed,
                    primary("New local group", &shell::palette(model.dark)),
                )
                .clicked()
            {
                self.screen = Some(Screen::Create);
                self.focus_name = true;
                self.notice = None;
            }
            if ui
                .add_enabled(self.page.is_none(), egui::Button::new("Refresh groups"))
                .clicked()
            {
                self.queue_page(app, None);
            }
        });
        ui.add_space(4.0);
        ui.label(RichText::new("Saved groups").strong());
        if !model.chats.iter().any(|chat| chat.group && local(chat.id)) {
            ui.weak("No saved fixture groups yet.");
        }
        for chat in model
            .chats
            .iter()
            .filter(|chat| chat.group && local(chat.id))
        {
            ui.push_id(chat.id, |ui| {
                if ui
                    .add_enabled(enabled, egui::Button::new(&chat.name).truncate())
                    .clicked()
                {
                    self.select(chat.id);
                }
            });
        }
        if let Some(next) = self.next
            && ui
                .add_enabled(self.page.is_none(), egui::Button::new("More saved groups"))
                .clicked()
        {
            self.queue_page(app, Some(next));
        }
        if self.page.is_some() {
            ui.weak("Reading saved groups…");
        }
    }

    fn show_create(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        enabled: bool,
        p: &shell::Palette,
    ) {
        ui.label(RichText::new("Create a fixture group").strong());
        ui.label("Group name");
        ui.add_enabled(
            enabled,
            egui::TextEdit::singleline(&mut self.name)
                .id(egui::Id::new((MODAL, "group-name")))
                .hint_text("For example: Weekend plan")
                .margin(egui::Margin::symmetric(9, 6))
                .char_limit(160)
                .desired_width(f32::INFINITY),
        );
        ui.label(
            RichText::new("Local slot 1 starts as the owner.")
                .color(p.muted)
                .size(12.5),
        );
        ui.add_space(4.0);
        let valid = !self.name.trim().is_empty() && self.name.trim().len() <= 160;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(
                    enabled && valid && !self.recovery_needed,
                    primary("Create group", p),
                )
                .clicked()
            {
                self.submit_create(app);
            }
            if ui
                .add_enabled(enabled, egui::Button::new("Back to saved groups"))
                .clicked()
            {
                self.screen = Some(Screen::List);
            }
        });
    }

    fn show_roster(
        &mut self,
        ui: &mut Ui,
        chat: u64,
        enabled: bool,
        p: &shell::Palette,
        allow_info: bool,
    ) -> Option<u64> {
        let mut opening = None;
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(enabled, egui::Button::new("Back to saved groups"))
                .clicked()
            {
                self.screen = Some(Screen::List);
                self.notice = None;
            }
            if ui
                .add_enabled(enabled, egui::Button::new("Refresh roster"))
                .clicked()
            {
                self.select(chat);
            }
        });
        let Some(roster) = self
            .roster
            .as_ref()
            .filter(|group| group.revision.conversation() == chat as i64)
        else {
            if self.busy() {
                ui.weak("Reading the saved roster…");
            }
            return opening;
        };
        let group_title = self.info_titles.name(chat as i64).unwrap_or(&roster.label);
        let shown_title = info::plain_title(group_title);
        ui.add(egui::Label::new(RichText::new(&shown_title).size(17.0).strong()).truncate());
        ui.weak(format!(
            "{} local slots · revision {}",
            roster.members.len(),
            roster.revision.number()
        ));
        ui.horizontal_wrapped(|ui| {
            if ui
                .add_enabled(enabled, primary("Open conversation", p))
                .clicked()
            {
                opening = Some(chat);
            }
            if ui
                .add_enabled(
                    enabled && !self.polls.writing(),
                    egui::Button::new("Local polls"),
                )
                .clicked()
                && self.polls.enter(chat as i64, &shown_title)
            {
                self.screen = Some(Screen::Polls(chat));
            }
            if allow_info {
                let button = ui.add_enabled(
                    enabled
                        && self.intent.is_none()
                        && !self.polls.writing()
                        && self.info.can_open(),
                    egui::Button::new("Group info"),
                );
                if matches!(self.screen, Some(Screen::Roster(id)) if id == chat)
                    && opening.is_none()
                    && info::activated(button, info::fresh_activation(ui.ctx()))
                {
                    self.screen = Some(Screen::Info(chat));
                }
            }
        });
        if matches!(self.screen, Some(Screen::Info(_))) {
            return None;
        }
        let mine = roster
            .members
            .iter()
            .find(|row| row.actor == viewer())
            .map(|row| row.role);
        let manages = matches!(mine, Some(FixtureRole::Owner | FixtureRole::Admin));
        let revision = roster.revision;
        if manages {
            let parsed = self
                .slot
                .trim()
                .parse::<u32>()
                .ok()
                .and_then(FixtureActorId::new);
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled(
                    enabled,
                    egui::TextEdit::singleline(&mut self.slot)
                        .id(egui::Id::new((MODAL, "slot", chat)))
                        .hint_text("Fixture slot")
                        .margin(egui::Margin::symmetric(9, 5))
                        .char_limit(10)
                        .desired_width(118.0),
                );
                if let Some(member) = parsed
                    && ui
                        .add_enabled(enabled, egui::Button::new("Add slot"))
                        .clicked()
                {
                    self.intent = Some(Intent {
                        revision,
                        change: Change::Add(member),
                        label: "Add local slot",
                    });
                } else if parsed.is_none() {
                    ui.add_enabled(false, egui::Button::new("Add slot"));
                }
            });
        }
        let owner_count = roster
            .members
            .iter()
            .filter(|m| m.role == FixtureRole::Owner)
            .count();
        ui.add_space(4.0);
        ui.label(RichText::new("Members").strong());
        for member in &roster.members {
            ui.push_id(member.actor.get(), |ui| {
                ui.separator();
                ui.horizontal(|ui| {
                    ui.label(format!(
                        "Slot {}{}",
                        member.actor.get(),
                        if member.actor == viewer() {
                            " · You"
                        } else {
                            ""
                        }
                    ));
                    ui.label(
                        RichText::new(role_text(member.role))
                            .size(12.5)
                            .color(p.muted),
                    );
                    if mine == Some(FixtureRole::Owner)
                        || (mine == Some(FixtureRole::Admin) && member.role == FixtureRole::Member)
                    {
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(
                                    enabled,
                                    egui::Button::new(format!(
                                        "Manage slot {}",
                                        member.actor.get()
                                    )),
                                )
                                .clicked()
                            {
                                self.selected_member = (self.selected_member != Some(member.actor))
                                    .then_some(member.actor);
                                self.intent = None;
                            }
                        });
                    }
                });
                if self.selected_member == Some(member.actor) && manages {
                    let sole_owner = member.role == FixtureRole::Owner && owner_count == 1;
                    ui.indent("role-actions", |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if mine == Some(FixtureRole::Owner) {
                                for (role, label) in [
                                    (FixtureRole::Member, "Make member"),
                                    (FixtureRole::Admin, "Make admin"),
                                    (FixtureRole::Owner, "Make owner"),
                                ] {
                                    if role != member.role
                                        && ui
                                            .add_enabled(
                                                enabled && !sole_owner,
                                                egui::Button::new(label),
                                            )
                                            .clicked()
                                    {
                                        self.intent = Some(Intent {
                                            revision,
                                            change: Change::SetRole {
                                                member: member.actor,
                                                role,
                                            },
                                            label,
                                        });
                                    }
                                }
                            }
                            if ui
                                .add_enabled(
                                    enabled && !sole_owner,
                                    egui::Button::new("Remove slot"),
                                )
                                .clicked()
                            {
                                self.intent = Some(Intent {
                                    revision,
                                    change: Change::Remove(member.actor),
                                    label: "Remove local slot",
                                });
                            }
                        });
                        if sole_owner {
                            ui.weak("Keep at least one owner.");
                        }
                    });
                }
            });
        }
        opening
    }

    fn show_intent(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        enabled: bool,
        p: &shell::Palette,
    ) {
        if let Some(action) = self.intent {
            ui.separator();
            let target = match action.change {
                Change::Add(id) | Change::Remove(id) | Change::SetRole { member: id, .. } => id,
            };
            ui.label(format!("{} · slot {}?", action.label, target.get()));
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(enabled, primary("Confirm roster change", p))
                    .clicked()
                {
                    self.intent = None;
                    self.submit_change(app, action);
                }
                if ui.button("Cancel change").clicked() {
                    self.intent = None;
                }
            });
        }
    }
}

fn primary(label: &'static str, p: &shell::Palette) -> egui::Button<'static> {
    egui::Button::new(RichText::new(label).color(p.on_accent).strong())
        .fill(p.accent)
        .corner_radius(8)
}

fn role_text(role: FixtureRole) -> &'static str {
    match role {
        FixtureRole::Member => "Member",
        FixtureRole::Admin => "Admin",
        FixtureRole::Owner => "Owner",
    }
}

impl DurableText {
    pub(super) fn initialize_groups(&mut self, model: &mut Model) -> Result<(), Error> {
        let page = self
            .app
            .inbox_page(Filter::Groups, None, GROUP_PAGE)?
            .wait()?;
        self.groups.next = page.next;
        self.apply_group_page(model, page);
        Ok(())
    }

    fn apply_group_page(&mut self, model: &mut Model, page: Page) {
        for row in page.rows {
            if row.kind == ConversationKind::FixtureGroup
                && row.id > 0
                && self.controls.apply_chat_summary(model, &row)
            {
                let id = row.id as u64;
                let ChatSummary {
                    label,
                    preferences,
                    latest,
                    unread,
                    ..
                } = row;
                self.attach_group(model, id, label, Some(preferences), unread);
                if latest.is_some() {
                    self.groups.have_history.insert(id);
                }
            }
        }
    }

    fn attach_group(
        &mut self,
        model: &mut Model,
        id: u64,
        label: String,
        preferences: Option<Preferences>,
        unread: i64,
    ) {
        let label = self
            .groups
            .info_titles
            .name(id as i64)
            .map(str::to_owned)
            .unwrap_or(label);
        if let Some(chat) = model.chats.iter_mut().find(|chat| chat.id == id) {
            chat.name = label;
            chat.group = true;
            chat.about = LOCAL_ABOUT.to_owned();
            return;
        }
        let prefs = preferences.unwrap_or_default();
        model.chats.push(Chat {
            id,
            name: label,
            initials: "LG".to_owned(),
            about: LOCAL_ABOUT.to_owned(),
            group: true,
            unread: usize::try_from(unread).unwrap_or_default(),
            pinned: prefs.pinned,
            muted: prefs.muted,
            messages: Vec::new(),
            draft: String::new(),
            reply_to: None,
        });
        self.chats.entry(id).or_default();
        self.controls.track_inserted_group(id, prefs);
        self.controls.mark_inbox_dirty();
    }

    pub(super) fn attach_saved_group(
        &mut self,
        model: &mut Model,
        id: u64,
        label: String,
        preferences: Preferences,
        has_history: bool,
        unread: i64,
    ) {
        self.attach_group(model, id, label, Some(preferences), unread);
        if has_history {
            self.groups.have_history.insert(id);
        }
    }

    pub(super) fn poll_groups(&mut self, model: &mut Model) -> bool {
        let (roster, page, pending) = self.groups.poll(&self.app);
        if let Some(page) = page {
            self.apply_group_page(model, page);
        }
        if let Some(roster) = roster {
            let id = roster.revision.conversation() as u64;
            self.attach_group(model, id, roster.label.clone(), None, 0);
            if matches!(self.groups.screen, Some(Screen::Roster(chat)) if chat == id) {
                self.groups.roster = Some(roster);
            }
        }
        if let Some(active) = model.active_chat()
            && active.group
            && !self.is_whatsapp_group(active.id)
            && self.groups.started_history.insert(active.id)
            && let Some(chat) = self.chats.get_mut(&active.id)
        {
            chat.refresh = true;
            chat.notice = Some("Loading saved group history…");
        }
        pending
    }

    pub(crate) fn group_has_saved_history(&self, id: u64) -> bool {
        self.groups.have_history.contains(&id)
    }

    pub(crate) fn open_group_dialog(&mut self, ctx: &Context) {
        ctx.memory_mut(|memory| memory.close_popup());
        self.groups.info.close(ctx);
        self.groups.screen = Some(Screen::List);
        self.groups.selected_member = None;
        self.groups.intent = None;
        ctx.request_repaint();
    }

    pub(crate) fn group_dialog_open(&self) -> bool {
        self.groups.screen.is_some()
    }

    pub(crate) fn group_info_open(&self) -> bool {
        matches!(self.groups.screen, Some(Screen::Info(_)))
    }

    pub(crate) fn revoke_group_info(&mut self, ctx: &Context) {
        if let Some(Screen::Info(group)) = self.groups.screen {
            self.groups.info.close(ctx);
            self.groups.screen = Some(Screen::Roster(group));
        }
    }

    fn group_info_owner(&self, ctx: &Context) -> Option<info::Owner> {
        if !self.is_workspace()
            || self.broken
            || self.groups.busy()
            || self.groups.polls.writing()
            || self.image_dialog_open()
            || self.scoped_editor_open()
            || self.forward_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || crate::timeline::dialog_open(ctx)
            || crate::command_palette::is_open(ctx)
            || ctx.input(|input| input.viewport().close_requested())
        {
            return None;
        }
        Some(info::Owner {
            window: NonZeroU64::new(shell::view_session_id(ctx))?,
            actor: self.reading_scope_nonce(),
        })
    }

    fn group_info_visit(&self, owner: Option<info::Owner>) -> Option<(info::Owner, i64)> {
        let Some(Screen::Info(group)) = self.groups.screen else {
            return None;
        };
        Some((owner?, i64::try_from(group).ok()?))
    }

    #[cfg(test)]
    pub(crate) fn drain_workspace_group_info_for_test(&self, chat: i64) {
        self.app
            .fixture_group_info(chat, viewer())
            .unwrap()
            .wait()
            .unwrap();
    }

    pub(crate) fn group_dialog(&mut self, ui: &Ui, model: &mut Model) {
        let ctx = ui.ctx();
        let owner = self.group_info_owner(ctx);
        if matches!(self.groups.screen, Some(Screen::Info(_)))
            && !self.groups.info.belongs(self.group_info_visit(owner))
        {
            self.revoke_group_info(ctx);
            if owner.is_none() {
                // Don't draw the old roster over a newly assigned owner.
                self.groups.screen = None;
            }
        }
        let visible = matches!(self.groups.screen, Some(Screen::Polls(_)));
        if self.groups.polls.update(&self.app, ctx, visible) {
            ctx.request_repaint_after(Duration::from_millis(16));
        }
        #[cfg(target_os = "linux")]
        let linked = &self.whatsapp_chats;
        #[cfg(target_os = "linux")]
        let local = |chat| !linked.get(&chat).is_some_and(|(_, group)| *group);
        #[cfg(not(target_os = "linux"))]
        let local = |_| true;
        if !ctx.input(|input| input.viewport().close_requested())
            && let Some(chat) = self
                .groups
                .show(&self.app, ctx, model, self.broken, owner, local)
        {
            self.clear_history_view();
            shell::open_saved_chat(ui, model, chat);
        }
        // Recheck AFTER actual UI dispatch: same-frame Close/Escape/Back
        // or other foreground assignment must beat an already-ready reply.
        let owner = self.group_info_owner(ctx);
        let current = self.group_info_visit(owner);
        if let Some(change) = self
            .groups
            .info
            .poll(&self.app, ctx, current, owner, viewer())
        {
            let group = change.group();
            if self.groups.info_titles.observe(change)
                && let Some(label) = self.groups.info_titles.name(group)
            {
                // Presentation only. No poll reload, ballot, draft or navigation.
                self.groups.polls.refresh_display_title(group, label);
                if let Ok(id) = u64::try_from(group)
                    && let Some(chat) = model
                        .chats
                        .iter_mut()
                        .find(|chat| chat.id == id && chat.group)
                {
                    chat.name = label.to_owned();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
