//! Native controls for the exact linked chat. Only explicit review or the
//! local connection panel can be opened from this pane.

use std::time::{Duration, Instant};

use eframe::egui::{self, Context, Key, Ui};

use crate::{
    durable_text::DurableText,
    model::Model,
    whatsapp_link::{ComposeState, Link},
};

pub(super) const HEIGHT: f32 = 96.0;
pub(super) const INLINE_HEIGHT: f32 = 152.0;

pub(super) enum Action {
    None,
    Write,
    ShareStaticLocation,
    ShareContactCard,
    CreateGroupPoll,
    Connection,
    SharedMedia,
    ContactCard,
    ContactAbout,
    SavedUnread,
    RecentCalls,
    SharedWallpaper(crate::whatsapp_link::SharedWallpaperChoice),
    GroupInfo,
    Stars,
}

struct Focus {
    view: u64,
    selection: u64,
    chat: u64,
    expires: Instant,
}

#[derive(Default)]
pub(super) struct Dock {
    focus: Option<Focus>,
}

impl Dock {
    pub(super) fn focus_chat(&mut self, ctx: &Context, chat: u64) {
        self.focus = Some(Focus {
            view: super::view_session_id(ctx),
            selection: super::selection_generation(ctx),
            chat,
            expires: Instant::now() + Duration::from_secs(1),
        });
        ctx.request_repaint();
    }

    pub(super) fn clear_focus(&mut self) {
        self.focus = None;
    }

    fn ready_focus(&mut self, ctx: &Context, chat: u64, rendered: bool) -> bool {
        let Some(focus) = &self.focus else {
            return false;
        };
        if focus.view != super::view_session_id(ctx)
            || focus.selection != super::selection_generation(ctx)
            || focus.chat != chat
            || focus.expires <= Instant::now()
            || ctx.input(|input| {
                input.viewport().close_requested()
                    || input.raw.events.iter().any(|event| {
                        matches!(
                            event,
                            egui::Event::Key {
                                pressed: true,
                                repeat: false,
                                ..
                            } | egui::Event::PointerButton { pressed: true, .. }
                                | egui::Event::Text(_)
                                | egui::Event::Paste(_)
                        )
                    })
            })
        {
            self.clear_focus();
        } else if rendered
            && ctx.input(|input| {
                !input.pointer.any_down()
                    && !input.key_down(Key::Enter)
                    && !input.key_down(Key::Space)
            })
        {
            self.clear_focus();
            return true;
        } else {
            ctx.request_repaint_after(Duration::from_millis(40));
        }
        false
    }

    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        durable: &DurableText,
        link: &mut Link,
        ordinary: bool,
    ) -> Action {
        let chat = model.active;
        if link.inline_send_open(chat) {
            self.clear_focus();
            link.show_inline_send(ui, model, durable, ordinary);
            return Action::None;
        }
        if durable.linked_date_open(chat) {
            self.clear_focus();
            ui.weak("Return to latest to write or change this conversation.");
            return Action::None;
        }
        let Some(state) = link.compose_state(durable, chat) else {
            self.clear_focus();
            return Action::None;
        };
        let ctx = ui.ctx().clone();
        let group = durable.is_whatsapp_group(chat);
        let own = durable.is_whatsapp_self_chat(chat);
        let group_view = (!group && !own)
            || (crate::inbox::ordinary_linked_route(&ctx, durable, chat)
                && durable.context_chat(chat).is_none()
                && !durable.history_pending(chat));
        let write = ordinary && group_view && state == ComposeState::Ready;
        let settings = ordinary && state.can_open_link() && link.connection_caption().is_some();
        let focus = self.ready_focus(&ctx, chat, write || settings);
        let mut action = Action::None;
        ui.push_id(
            (
                "linked-dock",
                super::view_session_id(&ctx),
                super::selection_generation(&ctx),
                chat,
            ),
            |ui| {
                ui.horizontal_wrapped(|ui| {
                    if write || settings {
                        let (label, next) = if write {
                            (
                                if group {
                                    "Write WhatsApp group text…"
                                } else if own {
                                    "Write to yourself…"
                                } else if crate::inbox::ordinary_linked_route(&ctx, durable, chat)
                                    && durable.context_chat(chat).is_none()
                                    && !durable.history_pending(chat) {
                                    "Write WhatsApp text"
                                } else {
                                    "Write WhatsApp text…"
                                },
                                Action::Write,
                            )
                        } else {
                            ("WhatsApp connection…", Action::Connection)
                        };
                        let button = ui.push_id(("primary", write), |ui| ui.button(label)).inner;
                        if focus {
                            button.request_focus();
                        } else if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = next;
                            return;
                        }
                    }
                    if ordinary && !group && !own
                        && link.can_open_contact_about(&ctx, durable, chat)
                    {
                        let button = ui.button("WhatsApp About…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::ContactAbout;
                            return;
                        }
                    }
                    if write && group && link.can_create_group_poll(&ctx, durable, chat) {
                        let button = ui.button("Create group poll…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::CreateGroupPoll;
                            return;
                        }
                    }
                    if write && !group && !own && link.can_share_direct_content(&ctx, durable, chat) {
                        let card = ui.button("Share contact card…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &card) {
                            action = Action::ShareContactCard;
                            return;
                        }
                    }
                    if write && !own && link.can_share_static_location(&ctx, durable, chat) {
                        let location = ui.button(if group {
                            "Share static location with group…"
                        } else {
                            "Share static location…"
                        });
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &location) {
                            action = Action::ShareStaticLocation;
                            return;
                        }
                    }
                    if ordinary && !own && link.can_review_saved_unread(durable, chat) {
                        let button = ui.button("Review unread…").on_hover_text(
                            "Open locally saved unread messages without marking them read",
                        );
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::SavedUnread;
                            return;
                        }
                    }
                    if ordinary && !group && !own && link.can_open_recent_calls(durable, chat) {
                        let button = ui.button("Recent call observations…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::RecentCalls;
                            return;
                        }
                    }
                    if ordinary && !own && durable.whatsapp_saved_route(chat).is_some() {
                        let button = ui.button("Shared media & files…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::SharedMedia;
                            return;
                        }
                    }
                    if ordinary && !own && !group
                        && let Some(choice) = link.shared_wallpaper_choice(&ctx, durable, chat)
                    {
                        let button = ui.push_id(choice.gesture_key(), |ui| {
                            if choice.reset {
                                ui.button("Restore default background")
                            } else {
                                let caption = egui::RichText::new("Use shared solid background")
                                    .color(super::palette(model.dark).ink);
                                ui.add(egui::Button::new(caption).fill(choice.swatch(model.dark)))
                            }
                        }).inner.on_hover_text("Only changes this chat on this device for this connection. Nothing is sent.");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::SharedWallpaper(choice);
                            return;
                        }
                    }
                    if !group
                        && !own
                        && ordinary
                        && link.can_review_contact_card(&ctx, durable, chat)
                    {
                        let button = ui.button("Recent contact card…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::ContactCard;
                            return;
                        }
                    }
                    if group && ordinary && link.can_open_group_info(durable, chat) {
                        let button = ui.button("WhatsApp group info…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::GroupInfo;
                            return;
                        }
                    }
                    if ordinary && !own && link.can_open_linked_stars(durable, chat) {
                        let button = ui.button("Stars observed in WhatsApp…");
                        if crate::whatsapp_link::fresh_link_activation(&ctx, &button) {
                            action = Action::Stars;
                        }
                    }
                });
            },
        );

        if state == ComposeState::Ready && !ordinary {
            ui.weak("Return to the active chat view to write.");
        } else if state == ComposeState::Ready && !group_view {
            ui.weak(if own {
                "Return to the latest messages in your own chat before writing."
            } else {
                "Open All chats or WhatsApp only and return to the latest group messages before writing."
            });
        } else if let Some(hint) = state.hint() {
            ui.weak(hint);
        }
        if let Some(note) = link.send_notice(chat) {
            ui.weak(note);
        }
        if !group
            && !own
            && let Some(note) = link.private_removals_notice()
        {
            ui.weak(note);
        }
        action
    }
}
