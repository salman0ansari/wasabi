//! Local read of verified saved mention rows inside the current Group Details.
//! Never fetch history, update reading state, or hand any row to a send path.
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eframe::egui::{self, Context, Ui, ViewportId};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        compose_drafts::Route,
        group_mentions::{Choice, ContextRow, SavedMention},
    },
};

use super::{GroupInfoData, MEMBER_REVIEW_NS, boot_ns, fresh_activation};
use crate::durable_text::DurableText;

const WAIT: Duration = Duration::from_millis(50);

// Group Details issues leave_revision only for one verified own participant
// in an exact standalone group. Use the presence of that proof, not its
// value, as a read-only fence. It never authorizes a leave here.
pub(super) fn deadline(snapshot: &GroupInfoData) -> Option<u64> {
    if snapshot.leave_revision.is_none()
        || snapshot.leave_attempted
        || snapshot.disappearing_seconds != Some(0)
        || snapshot.subject.is_none()
        || snapshot.roster.iter().filter(|member| member.mine).count() != 1
    {
        return None;
    }
    let fetched_ms = u64::try_from(snapshot.fetched_ms)
        .ok()
        .filter(|ms| *ms > 0)?;
    let now_ms = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()?;
    let age_ns = now_ms.checked_sub(fetched_ms)?.checked_mul(1_000_000)?;
    let remaining = MEMBER_REVIEW_NS.checked_sub(age_ns).filter(|ns| *ns > 0)?;
    boot_ns()?.checked_add(remaining)
}

#[derive(Clone, Copy)]
pub(super) enum Action {
    Details,
    Context(Choice),
    Return,
}

enum State {
    Loading(Ticket<Vec<SavedMention>>),
    List(Vec<SavedMention>),
    LoadingContext(Ticket<Vec<ContextRow>>),
    Context(Vec<ContextRow>),
    Unavailable,
    Changed,
}

pub(super) struct Page {
    route: Route,
    window: ViewportId,
    state: State,
    armed: bool,
}

impl Page {
    pub(super) fn open(ctx: &Context, durable: &DurableText, route: Route) -> Self {
        Self {
            route,
            window: ctx.viewport_id(),
            state: Self::list(durable, route),
            armed: false,
        }
    }

    fn list(durable: &DurableText, route: Route) -> State {
        durable
            .whatsapp_saved_group_mentions(route)
            .map_or(State::Unavailable, State::Loading)
    }

    pub(super) fn current(&self, ctx: &Context, route: Route) -> bool {
        self.window == ctx.viewport_id() && self.route == route
    }

    pub(super) fn invalidate(&mut self) {
        self.state = State::Changed;
        self.armed = false;
    }

    pub(super) fn poll(&mut self, ctx: &Context) {
        let next = match &self.state {
            State::Loading(ticket) => ticket
                .poll()
                .map(|result| result.map_or(State::Unavailable, State::List)),
            State::LoadingContext(ticket) => ticket
                .poll()
                .map(|result| result.map_or(State::Unavailable, State::Context)),
            _ => None,
        };
        if let Some(next) = next {
            self.state = next;
            self.armed = false;
        }
        if !self.armed
            && ctx.input(|i| {
                i.raw.events.is_empty()
                    && !i.pointer.any_down()
                    && !i.key_down(egui::Key::Enter)
                    && !i.key_down(egui::Key::Space)
            })
        {
            self.armed = true;
        }
    }

    pub(super) fn navigate(&mut self, ctx: &Context, durable: &DurableText, action: Action) {
        self.state = match (action, &self.state) {
            (Action::Context(choice), State::List(rows))
                if rows.iter().any(|m| m.choice == choice) =>
            {
                durable
                    .whatsapp_saved_group_mention_context(self.route, choice)
                    .map_or(State::Unavailable, State::LoadingContext)
            }
            (
                Action::Return,
                State::LoadingContext(_) | State::Context(_) | State::Unavailable | State::Changed,
            ) => Self::list(durable, self.route),
            _ => return,
        };
        self.armed = false;
        ctx.request_repaint();
    }

    pub(super) fn show(&self, ui: &mut Ui, durable: &DurableText, ready: bool) -> Option<Action> {
        if ui.button("Back to group details").clicked() {
            return Some(Action::Details);
        }
        ui.heading("Mentions of you");
        ui.weak(
            "Verified mentions already saved in this group. No history is fetched or marked read.",
        );
        if !ready {
            ui.weak(
                "The group review changed or expired. Open Group Details again to check access.",
            );
            return None;
        }
        let mut action = None;
        match &self.state {
            State::Loading(_) | State::LoadingContext(_) => {
                ui.spinner();
                ui.weak("Checking saved messages…");
                ui.ctx().request_repaint_after(WAIT);
            }
            State::List(rows) if rows.is_empty() => {
                ui.label("No verified mentions in this recent saved window.");
            }
            State::List(rows) => {
                egui::ScrollArea::vertical()
                    .id_salt("saved-verified-mentions")
                    .max_height(300.)
                    .show(ui, |ui| {
                        for row in rows {
                            message(ui, durable, &row.body, row.created_ms, false);
                            let button = ui
                                .add_enabled(self.armed, egui::Button::new("View saved context…"));
                            if action.is_none() && fresh_activation(ui.ctx(), &button) {
                                action = Some(Action::Context(row.choice));
                            }
                            ui.separator();
                        }
                    });
            }
            State::Context(rows) => {
                ui.strong("Saved mention context");
                ui.weak("Only verified saved mentions near the selected message are shown.");
                egui::ScrollArea::vertical()
                    .id_salt("saved-mention-context")
                    .max_height(300.)
                    .show(ui, |ui| {
                        for row in rows {
                            message(ui, durable, &row.body, row.created_ms, row.selected);
                            ui.separator();
                        }
                    });
                let back = ui.add_enabled(self.armed, egui::Button::new("Back to mentions"));
                if fresh_activation(ui.ctx(), &back) {
                    action = Some(Action::Return);
                }
            }
            State::Unavailable | State::Changed => {
                ui.weak("The saved mentions couldn’t be shown or have changed.");
                let retry =
                    ui.add_enabled(self.armed, egui::Button::new("Check saved mentions again"));
                if fresh_activation(ui.ctx(), &retry) {
                    action = Some(Action::Return);
                }
            }
        }
        action
    }
}

fn message(ui: &mut Ui, durable: &DurableText, body: &str, created_ms: i64, selected: bool) {
    if selected {
        ui.strong("Selected mention");
    }
    ui.weak(durable.activity_clock().format(created_ms).label);
    ui.add(egui::Label::new(body).selectable(false));
}
