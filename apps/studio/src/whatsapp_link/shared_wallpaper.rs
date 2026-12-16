//! One local visual choice for the exact open DM and current connection.
//! Not the WhatsApp theme setting; never sends, saves or interprets an image.
use std::sync::atomic::Ordering;

use eframe::egui::{Color32, Context, Key};
use wasabi_backend::whatsapp_text::compose_drafts::Route;

use crate::{durable_text::DurableText, model::Model, shell};

use super::{
    Session, Status,
    wire::{MAX_SHARED_WALLPAPERS, SharedWallpaper},
};

#[derive(Clone, Copy, PartialEq, Eq)]
struct Placement {
    workspace: u128,
    epoch: u64,
    window: u64,
    selection: u64,
    route: Route,
    wallpaper: SharedWallpaper,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Choice {
    place: Placement,
    pub(crate) reset: bool,
}

impl Choice {
    pub(crate) fn gesture_key(self) -> (u64, i64, u32, u32, bool) {
        let wall = self.place.wallpaper;
        (
            self.place.epoch,
            wall.version_ms,
            wall.light,
            wall.dark,
            self.reset,
        )
    }

    pub(crate) fn swatch(self, dark: bool) -> Color32 {
        let color = if dark {
            self.place.wallpaper.dark
        } else {
            self.place.wallpaper.light
        };
        let [_, r, g, b] = color.to_be_bytes();
        Color32::from_rgb(r, g, b)
    }
}

fn placement(
    ctx: &Context,
    durable: &DurableText,
    session: Option<&Session>,
    chat: u64,
) -> Option<Placement> {
    let worker = session?;
    let route = durable.whatsapp_compose_route(chat)?;
    if route.group
        || route.account == route.peer
        || !durable.archive_contains(chat, false)
        || !worker.live.load(Ordering::Acquire)
        || worker.unlink_requested()
        || !matches!(worker.status(), Status::Linked(account) if account==route.account)
        || !crate::inbox::ordinary_linked_route(ctx, durable, chat)
        || crate::timeline::find_open(ctx, chat)
        || durable.linked_find_open()
        || durable.context_chat(chat).is_some()
        || durable.history_pending(chat)
        || ctx.input(|i| i.viewport().close_requested() || i.key_pressed(Key::Escape))
    {
        return None;
    }
    let latest = worker.shared_wallpapers.lock().ok()?;
    if latest.len() > MAX_SHARED_WALLPAPERS {
        return None;
    }
    let wallpaper = latest.iter().find(|row| row.peer == route.peer).copied()?;
    Some(Placement {
        workspace: durable.reading_scope_nonce(),
        epoch: worker.epoch,
        window: shell::view_session_id(ctx),
        selection: shell::selection_generation(ctx),
        route,
        wallpaper,
    })
}

#[derive(Default)]
pub(super) struct Local {
    applied: Option<Placement>,
}

impl Local {
    pub(super) fn clear(&mut self) {
        self.applied = None;
    }

    pub(super) fn reconcile(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
    ) {
        let Some(applied) = self.applied else { return };
        let current = model
            .active_id()
            .filter(|_| model.query.trim().is_empty())
            .and_then(|chat| placement(ctx, durable, session, chat));
        // Later settings, search/route/selection changes and disconnect
        // revert to default. Never auto-apply or restore a replacement.
        if current != Some(applied) {
            self.clear();
        }
    }

    pub(super) fn choice(
        &self,
        ctx: &Context,
        durable: &DurableText,
        session: Option<&Session>,
        chat: u64,
    ) -> Option<Choice> {
        let place = placement(ctx, durable, session, chat)?;
        Some(Choice {
            place,
            reset: self.applied == Some(place),
        })
    }

    pub(super) fn apply(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        reviewed: Choice,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        if !model.query.trim().is_empty()
            || self.choice(ctx, durable, session, chat) != Some(reviewed)
        {
            return;
        }
        self.applied = (!reviewed.reset).then_some(reviewed.place);
        ctx.request_repaint();
    }
}
