//! Review an explicit own-profile About change. Do not read or infer the
//! current value or retain the proposed text beyond the local review.
use std::sync::atomic::Ordering;

use crate::shell;
use eframe::egui::{self, Context, Id, Key};

use super::{
    Session, Status,
    star_action::fresh_activation,
    wire::{AboutAction, AboutKind, AboutOutcome, MAX_ABOUT_TEXT, Scope, valid_about},
};

enum Phase {
    Draft(String),
    Confirm(AboutAction),
    Waiting(AboutKind),
    Note(&'static str),
}

struct View {
    ctx: Context,
    editor: Id,
    window: u64,
    epoch: u64,
    scope: Scope,
    armed: bool,
    phase: Phase,
}

impl View {
    fn current(&self, ctx: &Context, worker: &Session) -> bool {
        self.window == shell::view_session_id(ctx)
            && self.epoch == worker.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(),Status::Linked(scope) if scope==self.scope)
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.ctx
            .data_mut(|data| data.remove::<egui::text_edit::TextEditState>(self.editor));
        self.ctx
            .memory_mut(|memory| memory.surrender_focus(self.editor));
    }
}

#[derive(Default)]
pub(super) struct Panel {
    epoch: Option<u64>,
    pending: Option<(u64, Scope, AboutKind)>,
    view: Option<View>,
}

enum Click {
    None,
    Back,
    Replacement,
    Clear,
    Confirm,
}

impl Panel {
    pub(super) fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub(super) fn is_open(&self) -> bool {
        self.view.is_some()
    }
    pub(super) fn close(&mut self) {
        self.view = None;
    }

    pub(super) fn open(&mut self, ctx: &Context, worker: &Session) {
        let Status::Linked(scope) = worker.status() else {
            return;
        };
        let window = shell::view_session_id(ctx);
        if self.pending()
            || self.view.is_some()
            || !worker.live.load(Ordering::Acquire)
            || ctx.input(|input| input.viewport().close_requested())
        {
            return;
        }
        self.view = Some(View {
            ctx: ctx.clone(),
            editor: Id::new(("own-whatsapp-about-editor", window, worker.epoch)),
            window,
            epoch: worker.epoch,
            scope,
            armed: false,
            phase: Phase::Draft(String::new()),
        });
        ctx.request_repaint();
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: Option<&Session>) {
        let epoch = worker.map(|session| session.epoch);
        if self.epoch != epoch {
            self.epoch = epoch;
            self.pending = None;
            self.close();
            return;
        }
        let Some(worker) = worker else {
            return;
        };
        if let Ok((sequence, scope, kind, outcome)) = worker.about_results.try_recv()
            && self.pending == Some((sequence, scope, kind))
        {
            self.pending = None;
            if let Some(view) = self.view.as_mut()
                && view.scope == scope
                && matches!(view.phase,Phase::Waiting(action) if action==kind)
            {
                view.phase = Phase::Note(match outcome {
                    AboutOutcome::Acknowledged => {
                        "WhatsApp confirmed the About change. The previous value wasn’t fetched."
                    }
                    AboutOutcome::NotStarted => "No About request was started.",
                    AboutOutcome::Unknown => {
                        "The result isn’t confirmed. Wasabi won’t repeat the change. Check your About in WhatsApp on your phone."
                    }
                });
            }
            ctx.request_repaint();
        }
    }

    pub(super) fn show(&mut self, ctx: &Context, worker: Option<&Session>) {
        let (Some(mut view), Some(worker)) = (self.view.take(), worker) else {
            return;
        };
        if !view.current(ctx, worker) || ctx.input(|input| input.key_pressed(Key::Escape)) {
            return;
        }
        let modal=egui::Modal::new(Id::new(("own-whatsapp-about",view.window,view.epoch))).show(ctx,|ui|{
            ui.set_width(414.);
            ui.heading("My WhatsApp About");
            let mut click=Click::None;
            match &mut view.phase{
                Phase::Draft(text)=>{
                    ui.weak("Wasabi doesn’t fetch your current About. You can replace it or clear it.");
                    ui.add(egui::TextEdit::singleline(text).id(view.editor).desired_width(390.)
                        .char_limit(MAX_ABOUT_TEXT).hint_text("New About"));
                    if fresh_activation(ctx,&ui.add_enabled(valid_about(text.trim()),egui::Button::new("Review new About"))){
                        click=Click::Replacement;
                    }
                    if fresh_activation(ctx,&ui.button("Review clear About…")){click=Click::Clear;}
                }
                Phase::Confirm(action)=>{
                    let label=match action{
                        AboutAction::Set(text)=>{
                            ui.label("Replace your About with this text:");
                            ui.strong(text.as_str());
                            ui.weak("This will replace your current About without setting an expiration.");
                            "Confirm About change"
                        }
                        AboutAction::Clear=>{
                            ui.label("This removes your current About from your connected WhatsApp account.");
                            "Confirm clear About"
                        }
                    };
                    if fresh_activation(ctx,&ui.add_enabled(view.armed && !self.pending(),egui::Button::new(label))){
                        click=Click::Confirm;
                    }
                }
                Phase::Waiting(_)=>{ui.label("Waiting for the WhatsApp result. Closing doesn’t cancel an accepted request.");}
                Phase::Note(note)=>{ui.label(*note);}
            }
            if ui.button("Back to connection").clicked(){Click::Back}else{click}
        });
        if modal.should_close() || matches!(modal.inner, Click::Back) {
            return;
        }
        let phase = std::mem::replace(
            &mut view.phase,
            Phase::Note("No About change was submitted."),
        );
        view.phase = match (modal.inner, phase) {
            (Click::Replacement, Phase::Draft(text)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(AboutAction::Set(text.trim().to_owned()))
            }
            (Click::Clear, Phase::Draft(_)) => {
                view.armed = false;
                ctx.request_repaint();
                Phase::Confirm(AboutAction::Clear)
            }
            (Click::Confirm, Phase::Confirm(action))
                if view.current(ctx, worker) && !self.pending() =>
            {
                let kind = action.kind();
                if let Some(sequence) = worker.change_about(view.scope, action) {
                    self.pending = Some((sequence, view.scope, kind));
                    Phase::Waiting(kind)
                } else {
                    Phase::Note("Couldn’t hand off this About request. Wasabi won’t retry it.")
                }
            }
            (_, phase) => phase,
        };
        if !view.armed
            && matches!(&view.phase, Phase::Confirm(..))
            && ctx.input(|input| {
                input.raw.events.is_empty()
                    && !input.pointer.any_down()
                    && !input.key_down(Key::Enter)
                    && !input.key_down(Key::Space)
            })
        {
            view.armed = true;
            ctx.request_repaint();
        }
        self.view = Some(view);
    }
}
