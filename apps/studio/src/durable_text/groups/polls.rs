//! Real SQLite fixture polls within the local roster dialog. The worker owns
//! authorization, deadlines, votes and persisted results. There is no timeline
//! message, remote action, or private-ballot claim.
use std::{collections::BTreeSet, time::Duration};

use eframe::egui::{self, RichText, Ui};
use wasabi_backend::{
    application::{
        Error, FixturePollApplicationError as AppError, FixturePollTicket, LocalApplication,
    },
    group_polls::{
        FixtureOptionId, FixturePollClose, FixturePollCursor, FixturePollError as PollError,
        FixturePollMode, FixturePollPage, FixturePollScope, FixturePollState, FixturePollView,
        FixtureVoteOutcome, NewFixturePoll,
    },
    groups::FixtureRole,
};

use super::{MODAL, primary, viewer};
use crate::shell::Palette;

const PAGE: usize = 18;
const OPTIONS: usize = 8;
const DURATIONS: [(i64, &str); 4] = [
    (600_000, "10 minutes"),
    (3_600_000, "1 hour"),
    (86_400_000, "1 day"),
    (604_800_000, "1 week"),
];

#[derive(Clone, Copy, Default)]
enum Screen {
    #[default]
    List,
    Create,
    View(FixturePollScope),
}

#[derive(Clone, Copy)]
enum Read {
    Page(Option<FixturePollCursor>),
    View(FixturePollScope),
}

type AppResult<T> = Result<T, AppError>;

enum Pending {
    Page(
        Option<FixturePollCursor>,
        FixturePollTicket<FixturePollPage>,
    ),
    View(FixturePollScope, FixturePollTicket<FixturePollView>),
    Create(FixturePollTicket<FixturePollScope>),
    Vote(FixturePollScope, FixturePollTicket<FixtureVoteOutcome>),
    Close(FixturePollScope, FixturePollTicket<FixturePollClose>),
}

enum Completed {
    Page(Option<FixturePollCursor>, AppResult<FixturePollPage>),
    View(FixturePollScope, AppResult<FixturePollView>),
    Create(AppResult<FixturePollScope>),
    Vote(FixturePollScope, AppResult<FixtureVoteOutcome>),
    Close(FixturePollScope, AppResult<FixturePollClose>),
}

pub(super) struct Polls {
    group: Option<i64>,
    label: String,
    screen: Screen,
    page: Option<FixturePollPage>,
    page_from: Option<FixturePollCursor>,
    detail: Option<FixturePollView>,
    selection: BTreeSet<FixtureOptionId>,
    question: String,
    options: Vec<String>,
    mode: FixturePollMode,
    duration: usize,
    confirm_close: bool,
    pending: Option<Pending>,
    refresh: Option<Read>,
    notice: Option<&'static str>,
    uncertain_create: bool,
    deadline_read_requested: bool,
    #[cfg(test)]
    fixed_clock: Option<i64>,
}

impl Default for Polls {
    fn default() -> Self {
        Self {
            group: None,
            label: String::new(),
            screen: Screen::List,
            page: None,
            page_from: None,
            detail: None,
            selection: BTreeSet::new(),
            question: String::new(),
            options: Vec::new(),
            mode: FixturePollMode::Single,
            duration: 1,
            confirm_close: false,
            pending: None,
            refresh: None,
            notice: None,
            uncertain_create: false,
            deadline_read_requested: false,
            #[cfg(test)]
            fixed_clock: None,
        }
    }
}

impl Polls {
    pub(super) fn enter(&mut self, group: i64, label: &str) -> bool {
        if self.writing() {
            return false;
        }
        #[cfg(test)]
        let fixed_clock = self.fixed_clock;
        *self = Self {
            group: Some(group),
            label: label.to_owned(),
            refresh: Some(Read::Page(None)),
            #[cfg(test)]
            fixed_clock,
            ..Self::default()
        };
        true
    }

    pub(super) fn refresh_display_title(&mut self, group: i64, title: &str) {
        if self.group == Some(group) && self.label != title {
            self.label = title.to_owned();
        }
    }

    pub(super) fn layout_token(&self) -> (&'static str, i64) {
        match self.screen {
            Screen::List => ("poll-list", self.group.unwrap_or(0)),
            Screen::Create => ("poll-create", self.group.unwrap_or(0)),
            Screen::View(id) => ("poll-view", id.poll),
        }
    }

    pub(super) fn writing(&self) -> bool {
        matches!(
            self.pending,
            Some(Pending::Create(_) | Pending::Vote(_, _) | Pending::Close(_, _))
        )
    }

    fn busy(&self) -> bool {
        self.pending.is_some() || self.refresh.is_some()
    }

    fn manager(&self) -> bool {
        self.page
            .as_ref()
            .is_some_and(|page| matches!(page.viewer_role, FixtureRole::Owner | FixtureRole::Admin))
    }

    fn clock(&self) -> Option<i64> {
        #[cfg(test)]
        if let Some(ms) = self.fixed_clock {
            return Some(ms);
        }
        super::super::now_millis()
    }

    fn go(&mut self, plan: Read, notice: Option<&'static str>) {
        self.screen = match plan {
            Read::Page(_) => Screen::List,
            Read::View(id) => Screen::View(id),
        };
        self.detail = None;
        self.selection.clear();
        self.confirm_close = false;
        self.refresh = Some(plan);
        self.deadline_read_requested = false;
        self.notice = notice;
    }

    fn clear_form(&mut self) {
        self.question.clear();
        self.options = vec![String::new(), String::new()];
        self.mode = FixturePollMode::Single;
        self.duration = 1;
    }

    fn drop_access(&mut self) {
        self.page = None;
        self.detail = None;
        self.selection.clear();
        self.confirm_close = false;
        self.refresh = None;
    }

    fn finish_ticket(&mut self) -> Option<Completed> {
        let done = match self.pending.as_ref()? {
            Pending::Page(after, ticket) => Completed::Page(*after, ticket.poll()?),
            Pending::View(id, ticket) => Completed::View(*id, ticket.poll()?),
            Pending::Create(ticket) => Completed::Create(ticket.poll()?),
            Pending::Vote(id, ticket) => Completed::Vote(*id, ticket.poll()?),
            Pending::Close(id, ticket) => Completed::Close(*id, ticket.poll()?),
        };
        self.pending = None;
        Some(done)
    }

    fn reconcile(&mut self, result: Completed) {
        match result {
            Completed::Page(after, Ok(page)) => {
                self.page = Some(page);
                self.page_from = after;
                self.deadline_read_requested = false;
                if self.uncertain_create {
                    self.uncertain_create = false;
                    self.notice = Some(
                        "Saved polls refreshed. Check for your question before creating it again.",
                    );
                }
            }
            Completed::Page(_, Err(error)) => {
                self.page = None;
                self.report(&error);
            }
            Completed::View(id, Ok(detail)) => {
                if detail.revision.scope() == id
                    && matches!(self.screen, Screen::View(open) if open == id)
                {
                    self.selection = detail.own_selection.iter().copied().collect();
                    self.detail = Some(detail);
                    self.deadline_read_requested = false;
                }
            }
            Completed::View(_, Err(error)) => {
                self.detail = None;
                self.report(&error);
            }
            Completed::Create(Ok(id)) => {
                self.clear_form();
                self.go(Read::View(id), Some("Poll saved locally."));
            }
            Completed::Create(Err(error)) => {
                if matches!(
                    error,
                    AppError::Worker(_)
                        | AppError::ResponseConsumed
                        | AppError::Fixture(PollError::Storage)
                ) {
                    self.uncertain_create = true;
                    self.page = None;
                    self.go(
                        Read::Page(None),
                        Some("Could not verify creation. Checking saved polls…"),
                    );
                } else {
                    self.report(&error);
                }
            }
            Completed::Vote(id, result) => {
                let notice = match &result {
                    Ok(FixtureVoteOutcome::Replaced(_)) => "Vote saved locally.",
                    Ok(FixtureVoteOutcome::Unchanged(_)) => "This vote was already saved.",
                    Ok(FixtureVoteOutcome::CutoffSealed) => "Voting ended. No vote was recorded.",
                    Err(error) => error_text(error),
                };
                self.reconcile_action(id, notice, result.as_ref().err());
            }
            Completed::Close(id, result) => {
                let notice = match &result {
                    Ok(FixturePollClose::Closed) => "Poll closed locally.",
                    Ok(FixturePollClose::AlreadyClosed) => "The poll was already closed.",
                    Ok(FixturePollClose::Expired | FixturePollClose::CutoffSealed) => {
                        "Voting ended at the saved cutoff."
                    }
                    Err(error) => error_text(error),
                };
                self.reconcile_action(id, notice, result.as_ref().err());
            }
        }
    }

    fn reconcile_action(
        &mut self,
        id: FixturePollScope,
        notice: &'static str,
        error: Option<&AppError>,
    ) {
        if matches!(error, Some(AppError::Fixture(PollError::NotAccessible))) {
            self.drop_access();
            self.notice = Some(notice);
        } else {
            if matches!(error, Some(AppError::Fixture(PollError::Forbidden))) {
                self.page = None;
            }
            self.go(Read::View(id), Some(notice));
        }
    }

    fn report(&mut self, error: &AppError) {
        if matches!(error, AppError::Fixture(PollError::NotAccessible)) {
            self.drop_access();
        }
        self.notice = Some(error_text(error));
    }

    fn next_deadline(&self) -> Option<i64> {
        match self.screen {
            Screen::List => self
                .page
                .as_ref()?
                .rows
                .iter()
                .filter(|row| row.state == FixturePollState::Open)
                .map(|row| row.cutoff_ms)
                .min(),
            Screen::View(_) => self
                .detail
                .as_ref()
                .filter(|row| row.state == FixturePollState::Open)
                .map(|row| row.cutoff_ms),
            Screen::Create => None,
        }
    }

    pub(super) fn update(
        &mut self,
        app: &LocalApplication,
        ctx: &egui::Context,
        visible: bool,
    ) -> bool {
        #[cfg(test)]
        {
            self.fixed_clock =
                ctx.data(|data| data.get_temp(egui::Id::new((MODAL, "poll-test-clock"))));
        }
        if let Some(done) = self.finish_ticket() {
            self.reconcile(done);
        }
        let now = self.clock();
        if visible
            && !self.busy()
            && !self.deadline_read_requested
            && let (Some(now), Some(cutoff)) = (now, self.next_deadline())
        {
            let remaining = cutoff.saturating_sub(now);
            if remaining > 0 {
                ctx.request_repaint_after(Duration::from_millis(remaining as u64));
            } else {
                self.refresh = match self.screen {
                    Screen::View(id) => Some(Read::View(id)),
                    Screen::List => Some(Read::Page(self.page_from)),
                    Screen::Create => None,
                };
                self.deadline_read_requested = true;
            }
        }
        if self.pending.is_none()
            && let (Some(plan), Some(group)) = (self.refresh, self.group)
        {
            let Some(now) = now else {
                self.notice = Some("The local clock is unavailable. Nothing was changed.");
                self.refresh = None;
                return false;
            };
            let request = match plan {
                Read::Page(after) => app
                    .fixture_poll_page(group, viewer(), now, after, PAGE)
                    .map(|t| Pending::Page(after, t)),
                Read::View(id) => app
                    .fixture_poll(id, viewer(), now)
                    .map(|t| Pending::View(id, t)),
            };
            match request {
                Ok(ticket) => {
                    self.pending = Some(ticket);
                    self.refresh = None;
                }
                Err(AppError::Worker(Error::QueueFull)) => {}
                Err(error) => {
                    self.refresh = None;
                    self.report(&error);
                }
            }
        }
        self.busy()
    }

    fn submit_create(&mut self, app: &LocalApplication) {
        let Some((group, now)) = self.group.zip(self.clock()) else {
            self.notice = Some("The local clock is unavailable. Nothing was changed.");
            return;
        };
        let Some(cutoff_ms) = now.checked_add(DURATIONS[self.duration].0) else {
            self.notice = Some("The local clock cannot set that cutoff.");
            return;
        };
        let options: Vec<_> = self.options.iter().map(String::as_str).collect();
        let request = app.create_fixture_poll(
            viewer(),
            NewFixturePoll {
                conversation: group,
                now_ms: now,
                question: &self.question,
                options: &options,
                mode: self.mode,
                cutoff_ms,
            },
        );
        self.submit(request.map(Pending::Create), "Saving the poll…");
    }

    fn submit_vote(&mut self, app: &LocalApplication) {
        let Some((detail, now)) = self.detail.as_ref().zip(self.clock()) else {
            self.notice = Some("The local clock is unavailable. Nothing was changed.");
            return;
        };
        let id = detail.revision.scope();
        let picks: Vec<_> = self.selection.iter().copied().collect();
        let request = app.cast_fixture_poll_vote(viewer(), detail.revision, &picks, now);
        self.submit(request.map(|t| Pending::Vote(id, t)), "Saving your vote…");
    }

    fn submit_close(&mut self, app: &LocalApplication, id: FixturePollScope) {
        let Some(now) = self.clock() else {
            self.notice = Some("The local clock is unavailable. Nothing was changed.");
            return;
        };
        self.confirm_close = false;
        let request = app.close_fixture_poll(id, viewer(), now);
        self.submit(
            request.map(|t| Pending::Close(id, t)),
            "Closing the local poll…",
        );
    }

    fn submit(&mut self, request: AppResult<Pending>, pending: &'static str) {
        match request {
            Ok(ticket) => {
                self.pending = Some(ticket);
                self.notice = Some(pending);
            }
            Err(error) => self.report(&error),
        }
    }

    /// Returns true only for a deliberate return to the same saved roster.
    pub(super) fn show_body(&mut self, ui: &mut Ui, p: &Palette, available: bool) -> bool {
        let enabled = available && !self.busy();
        let mut back = false;
        ui.horizontal_wrapped(|ui| match self.screen {
            Screen::List => {
                back = ui
                    .add_enabled(enabled, egui::Button::new("Back to roster"))
                    .clicked();
                if ui
                    .add_enabled(enabled, egui::Button::new("Refresh polls"))
                    .clicked()
                {
                    self.go(Read::Page(None), None);
                }
            }
            Screen::Create | Screen::View(_) => {
                if ui
                    .add_enabled(enabled, egui::Button::new("Back to polls"))
                    .clicked()
                {
                    self.go(Read::Page(None), None);
                }
            }
        });
        if back {
            return true;
        }
        ui.label(
            RichText::new("Local polls")
                .size(17.0)
                .strong()
                .color(p.ink),
        );
        ui.add(egui::Label::new(RichText::new(&self.label).color(p.muted)).truncate());
        match self.screen {
            Screen::List => self.show_list(ui, p, enabled),
            Screen::Create => self.show_create(ui, enabled),
            Screen::View(id) => self.show_view(ui, p, id, enabled),
        }
        false
    }

    fn show_list(&mut self, ui: &mut Ui, p: &Palette, enabled: bool) {
        ui.label(
            RichText::new("Votes are saved for fixture slots. This is not a private ballot.")
                .size(12.5)
                .color(p.muted),
        );
        if ui
            .add_enabled(
                enabled && self.manager() && !self.uncertain_create,
                primary("New poll", p),
            )
            .clicked()
        {
            self.clear_form();
            self.screen = Screen::Create;
            self.notice = None;
            return;
        }
        let Some(page) = &self.page else {
            if self.busy() {
                ui.weak("Reading saved polls…");
            }
            return;
        };
        if page.rows.is_empty() {
            ui.weak("No polls have been saved for this group.");
        }
        let mut open = None;
        for row in &page.rows {
            ui.push_id(row.scope.poll, |ui| {
                ui.separator();
                let width = (ui.available_width() - 98.0).max(90.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            enabled,
                            egui::Button::new(row.question.as_str())
                                .min_size(egui::vec2(width, 26.0))
                                .truncate(),
                        )
                        .clicked()
                    {
                        open = Some(row.scope);
                    }
                    ui.label(
                        RichText::new(state_label(row.state))
                            .size(12.5)
                            .color(p.muted),
                    );
                });
            });
        }
        let newer = self.page_from.is_some();
        let older = page.next;
        if newer || older.is_some() {
            ui.horizontal_wrapped(|ui| {
                if newer
                    && ui
                        .add_enabled(enabled, egui::Button::new("Newest polls"))
                        .clicked()
                {
                    self.go(Read::Page(None), None);
                }
                if let Some(cursor) = older
                    && ui
                        .add_enabled(enabled, egui::Button::new("Older polls"))
                        .clicked()
                {
                    self.go(Read::Page(Some(cursor)), None);
                }
            });
        }
        if let Some(id) = open {
            self.go(Read::View(id), None);
        }
    }

    fn show_create(&mut self, ui: &mut Ui, enabled: bool) {
        ui.add_enabled_ui(enabled, |ui| {
            ui.label("Question");
            ui.add(
                egui::TextEdit::singleline(&mut self.question)
                    .id(egui::Id::new((MODAL, "poll-question")))
                    .hint_text("Ask the group")
                    .margin(egui::Margin::symmetric(9, 5))
                    .char_limit(240)
                    .desired_width(f32::INFINITY),
            );
            for (index, option) in self.options.iter_mut().enumerate() {
                ui.add(
                    egui::TextEdit::singleline(option)
                        .id(egui::Id::new((MODAL, "poll-option", index)))
                        .hint_text(format!("Option {}", index + 1))
                        .margin(egui::Margin::symmetric(9, 5))
                        .char_limit(96)
                        .desired_width(f32::INFINITY),
                );
            }
            ui.horizontal_wrapped(|ui| {
                if ui
                    .add_enabled(
                        self.options.len() < OPTIONS,
                        egui::Button::new("Add option"),
                    )
                    .clicked()
                {
                    self.options.push(String::new());
                }
                if ui
                    .add_enabled(
                        self.options.len() > 2,
                        egui::Button::new("Remove last option"),
                    )
                    .clicked()
                {
                    self.options.pop();
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.radio_value(&mut self.mode, FixturePollMode::Single, "Choose one");
                ui.radio_value(&mut self.mode, FixturePollMode::Multiple, "Choose several");
            });
            ui.horizontal_wrapped(|ui| {
                ui.label("Voting stays open for");
                egui::ComboBox::from_id_salt((MODAL, "poll-duration"))
                    .selected_text(DURATIONS[self.duration].1)
                    .show_ui(ui, |ui| {
                        for (index, (_, label)) in DURATIONS.into_iter().enumerate() {
                            ui.selectable_value(&mut self.duration, index, label);
                        }
                    });
            });
        });
    }

    fn show_view(&mut self, ui: &mut Ui, p: &Palette, id: FixturePollScope, enabled: bool) {
        if ui
            .add_enabled(enabled, egui::Button::new("Refresh results"))
            .clicked()
        {
            self.go(Read::View(id), None);
        }
        let Some(detail) = self.detail.as_ref() else {
            if self.busy() {
                ui.weak("Reading the saved poll…");
            }
            return;
        };
        ui.label(
            RichText::new(&detail.question)
                .strong()
                .size(16.0)
                .color(p.ink),
        );
        ui.label(
            RichText::new(format!(
                "{} · {} of {} current slots voted",
                state_label(detail.state),
                detail.voters,
                detail.enrolled,
            ))
            .color(p.muted)
            .size(12.5),
        );
        let absolute_minute = detail.cutoff_ms / 60_000;
        let day = super::super::civil_date(absolute_minute / 1_440);
        let minute = absolute_minute % 1_440;
        let second = (detail.cutoff_ms / 1_000) % 60;
        ui.label(
            RichText::new(format!(
                "Scheduled cutoff · {day} {:02}:{:02}:{second:02} UTC",
                minute / 60,
                minute % 60
            ))
            .size(12.5)
            .color(p.muted),
        );
        if detail.state != FixturePollState::Open {
            for row in &detail.options {
                ui.horizontal_wrapped(|ui| {
                    ui.label(&row.label);
                    ui.label(
                        RichText::new(vote_label(row.votes))
                            .size(12.5)
                            .color(p.muted),
                    );
                    if detail.own_selection.contains(&row.id) {
                        ui.label(RichText::new("Your choice").size(12.5).color(p.accent));
                    }
                });
            }
            return;
        }
        ui.add_enabled_ui(enabled, |ui| {
            ui.label(match detail.mode {
                FixturePollMode::Single => "Choose one option",
                FixturePollMode::Multiple => "Choose one or more options",
            });
            for row in &detail.options {
                ui.horizontal_wrapped(|ui| {
                    let count = RichText::new(vote_label(row.votes))
                        .size(12.5)
                        .color(p.muted);
                    let mut selected = self.selection.contains(&row.id);
                    match detail.mode {
                        FixturePollMode::Single => {
                            if ui.radio(selected, &row.label).clicked() {
                                self.selection.clear();
                                self.selection.insert(row.id);
                            }
                        }
                        FixturePollMode::Multiple => {
                            if ui.checkbox(&mut selected, &row.label).changed() {
                                if selected {
                                    self.selection.insert(row.id);
                                } else {
                                    self.selection.remove(&row.id);
                                }
                            }
                        }
                    }
                    ui.label(count);
                });
            }
        });
    }

    pub(super) fn show_footer(
        &mut self,
        app: &LocalApplication,
        ui: &mut Ui,
        p: &Palette,
        available: bool,
    ) {
        let enabled = available && !self.busy() && self.clock().is_some();
        match self.screen {
            Screen::Create => {
                ui.separator();
                let valid =
                    valid(&self.question, 240) && self.options.iter().all(|value| valid(value, 96));
                if ui
                    .add_enabled(
                        enabled && valid && self.manager(),
                        primary("Create poll", p),
                    )
                    .clicked()
                {
                    self.submit_create(app);
                }
            }
            Screen::View(id) => {
                let can_vote = self
                    .detail
                    .as_ref()
                    .is_some_and(|view| view.state == FixturePollState::Open);
                if can_vote {
                    ui.separator();
                    if self.confirm_close {
                        ui.label("Close voting for every local slot?");
                    }
                    ui.horizontal_wrapped(|ui| {
                        if self.confirm_close {
                            if ui
                                .add_enabled(
                                    enabled && self.manager(),
                                    primary("Confirm close poll", p),
                                )
                                .clicked()
                            {
                                self.submit_close(app, id);
                            }
                            if ui.button("Keep voting open").clicked() {
                                self.confirm_close = false;
                            }
                        } else {
                            if ui
                                .add_enabled(
                                    enabled && !self.selection.is_empty(),
                                    primary("Save vote", p),
                                )
                                .clicked()
                            {
                                self.submit_vote(app);
                            }
                            if self.manager()
                                && ui
                                    .add_enabled(
                                        enabled && !self.busy(),
                                        egui::Button::new("Close poll"),
                                    )
                                    .clicked()
                            {
                                self.confirm_close = true;
                            }
                        }
                    });
                }
            }
            Screen::List => {}
        }
        if let Some(notice) = self.notice {
            ui.label(RichText::new(notice).size(12.5).color(p.muted));
        }
    }
}

fn valid(text: &str, max_bytes: usize) -> bool {
    !text.trim().is_empty() && text.len() <= max_bytes
}

fn vote_label(votes: usize) -> String {
    match votes {
        1 => "1 vote".into(),
        _ => format!("{votes} votes"),
    }
}

fn state_label(state: FixturePollState) -> &'static str {
    match state {
        FixturePollState::Open => "Voting open",
        FixturePollState::Expired => "Voting ended",
        FixturePollState::ClosedByAdmin => "Closed",
    }
}

fn error_text(error: &AppError) -> &'static str {
    match error {
        AppError::Worker(Error::QueueFull) => "The local queue is full. Nothing was submitted.",
        AppError::Fixture(PollError::NotAccessible) => {
            "This fixture slot no longer has access to these polls."
        }
        AppError::Fixture(PollError::Forbidden) => {
            "Only the current owner or an admin can do that."
        }
        AppError::Fixture(PollError::InvalidQuestion) => {
            "Use a nonempty question of at most 240 bytes."
        }
        AppError::Fixture(PollError::InvalidOptions) => {
            "Use 2–8 distinct options, each no longer than 96 bytes."
        }
        AppError::Fixture(PollError::InvalidTime) => {
            "The local clock is earlier than a saved poll action. Nothing was changed."
        }
        AppError::Fixture(PollError::InvalidSelection) => "Choose valid options for this poll.",
        AppError::Fixture(PollError::StaleBallot) => {
            "The roster or vote changed. Review the saved choices before voting again."
        }
        AppError::Fixture(PollError::Closed | PollError::Expired) => {
            "Voting has ended. Nothing was changed."
        }
        _ => "Could not verify that poll action. Review the saved poll before retrying.",
    }
}
