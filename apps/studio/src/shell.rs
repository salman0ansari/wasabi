//! Studio's window composition. The same inbox and conversation are used at
//! every width. Only their placement and the back affordance change.

mod brand;
#[cfg(target_os = "linux")]
pub(crate) mod closed_inbound_check;
mod desktop;
#[cfg(target_os = "linux")]
mod linked_composer;
mod view_session;
pub use brand::{avatar, icon};
pub(crate) use desktop::{ThemeChoice, semibold_font};

use crate::{command_palette, composer, inbox, local_store::LocalSession, model::Model, timeline};
use eframe::egui::{
    self, Color32, Context, CursorIcon, FontId, Id, Key, Modifiers, Rect, Sense, Stroke, Ui,
    UiBuilder, pos2, vec2,
};

const HEADER: f32 = 68.0;
const SPLIT_AT: f32 = 740.0;

#[derive(Clone, Copy)]
pub struct Palette {
    pub surface: Color32,
    pub canvas: Color32,
    pub ink: Color32,
    pub muted: Color32,
    pub stroke: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub tint: Color32,
    pub hover: Color32,
}

pub fn palette(dark: bool) -> Palette {
    let rgb = Color32::from_rgb;
    if dark {
        Palette {
            surface: rgb(28, 37, 34),
            canvas: rgb(18, 25, 24),
            ink: rgb(243, 247, 241),
            muted: rgb(165, 181, 171),
            stroke: rgb(50, 64, 57),
            accent: rgb(167, 225, 137),
            on_accent: rgb(22, 42, 19),
            tint: rgb(41, 74, 54),
            hover: rgb(37, 50, 44),
        }
    } else {
        Palette {
            surface: Color32::WHITE,
            canvas: rgb(246, 246, 240),
            ink: rgb(27, 39, 33),
            muted: rgb(91, 104, 96),
            stroke: rgb(224, 229, 223),
            accent: rgb(25, 105, 61),
            on_accent: Color32::WHITE,
            tint: rgb(220, 241, 218),
            hover: rgb(241, 244, 240),
        }
    }
}

fn apply_theme(ctx: &Context, dark: bool, desktop: bool) {
    let p = palette(dark);
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.panel_fill = p.surface;
    v.window_fill = p.surface;
    v.window_stroke = Stroke::new(1.0_f32, p.stroke);
    v.extreme_bg_color = p.hover;
    v.faint_bg_color = p.canvas;
    v.hyperlink_color = p.accent;
    v.selection.bg_fill = p.tint;
    v.selection.stroke = Stroke::new(1.0_f32, p.accent);
    v.text_cursor.stroke = Stroke::new(1.5_f32, p.accent);
    v.widgets.noninteractive.fg_stroke.color = p.ink;
    v.widgets.noninteractive.bg_stroke.color = p.stroke;
    v.widgets.inactive.fg_stroke.color = p.ink;
    v.widgets.hovered.weak_bg_fill = p.hover;
    v.widgets.active.weak_bg_fill = p.tint;
    if desktop {
        v.menu_corner_radius = 8.into();
        v.window_corner_radius = 10.into();
        v.popup_shadow = egui::epaint::Shadow {
            offset: [0, 2],
            blur: 10,
            spread: 0,
            color: Color32::from_black_alpha(44),
        };
        v.widgets.inactive.corner_radius = 8.into();
        v.widgets.hovered.corner_radius = 8.into();
        v.widgets.active.corner_radius = 8.into();
    }
    v.interact_cursor = Some(CursorIcon::PointingHand);
    ctx.set_visuals(v);
    ctx.style_mut(|style| {
        style
            .text_styles
            .insert(egui::TextStyle::Body, FontId::proportional(15.0));
        style
            .text_styles
            .insert(egui::TextStyle::Button, FontId::proportional(14.0));
        style
            .text_styles
            .insert(egui::TextStyle::Small, FontId::proportional(12.5));
    });
}

#[derive(Default)]
pub struct Studio {
    pub model: Model,
    view_session: view_session::ViewSession,
    theme: Option<(bool, bool)>,
    conversation: bool,
    local: Option<LocalSession>,
    durable: Option<crate::durable_text::DurableText>,
    desktop: desktop::Desktop,
    desktop_preferences: Option<desktop::preferences::Sync>,
    starred_sidebar: bool,
    #[cfg(target_os = "linux")]
    whatsapp_link: crate::whatsapp_link::Link,
    #[cfg(target_os = "linux")]
    linked_dock: linked_composer::Dock,
    close_blocked: bool,
    discard_on_close: bool,
}

pub(crate) fn view_session_id(ctx: &Context) -> u64 {
    view_session::current(ctx)
}

#[cfg(target_os = "linux")]
const RECENT_LINKED_SELECTION: &str = "linked-workspace-explicit-selection";

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct OpenedWorkspaceChat {
    view: u64,
    selection: u64,
    chat: u64,
}

pub(crate) fn selection_generation(ctx: &Context) -> u64 {
    ctx.data(|data| data.get_temp(Id::new("explicit-chat-selection")))
        .unwrap_or_default()
}

/// An explicit open is distinct from a selection change: in compact mode
/// selecting the already active chat must still navigate to the conversation.
pub fn open_chat(ui: &Ui, model: &mut Model, id: u64) {
    model.select(id);
    announce_selection(ui, model, id);
}

pub(crate) fn open_saved_chat(ui: &Ui, model: &mut Model, id: u64) {
    if model.chats.iter().any(|chat| chat.id == id) {
        model.active = id;
        model.jump_to = None;
        announce_selection(ui, model, id);
    }
}

fn announce_selection(ui: &Ui, model: &Model, id: u64) {
    if model.active_id() == Some(id) {
        let generation = selection_generation(ui.ctx()).wrapping_add(1);
        #[cfg(target_os = "linux")]
        let recent = OpenedWorkspaceChat {
            view: view_session_id(ui.ctx()),
            selection: generation,
            chat: id,
        };
        ui.data_mut(|data| {
            data.insert_temp(Id::new("explicit-chat-selection"), generation);
            data.insert_temp(Id::new("open-chat"), id);
            #[cfg(target_os = "linux")]
            data.insert_temp(Id::new(RECENT_LINKED_SELECTION), recent);
        });
        ui.ctx().request_repaint();
    }
}

impl eframe::App for Studio {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.show(ctx);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        #[cfg(target_os = "linux")]
        self.whatsapp_link.close();
        if let Some(session) = self.durable.take()
            && session.close().is_err()
        {
            eprintln!("Wasabi Studio's database worker did not shut down cleanly.");
        }
        if !self.discard_on_close
            && let Some(local) = &mut self.local
            && !local.flush(&self.model)
        {
            eprintln!("Wasabi Studio couldn't save recent local changes on exit.");
        }
    }
}

impl Studio {
    pub(crate) fn open_local() -> Self {
        let (local, model) = LocalSession::open_profile();
        Self {
            local: Some(local),
            model,
            ..Self::default()
        }
    }

    pub(crate) fn open_durable(
        path: &std::path::Path,
    ) -> Result<Self, crate::durable_text::OpenError> {
        let (durable, model) = crate::durable_text::DurableText::open(path)?;
        Self::open_sqlite_session(durable, model)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_workspace(
        path: &std::path::Path,
    ) -> Result<Self, crate::durable_text::OpenError> {
        Self::open_link_capable_workspace(crate::durable_text::DurableText::open_workspace(path)?)
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn open_primary_workspace() -> Result<Self, crate::durable_text::OpenError> {
        Self::open_link_capable_workspace(
            crate::durable_text::DurableText::open_primary_workspace()?
        )
    }

    #[cfg(target_os = "linux")]
    fn open_link_capable_workspace(
        (durable, model): (crate::durable_text::DurableText, Model),
    ) -> Result<Self, crate::durable_text::OpenError> {
        let root = durable.whatsapp_root();
        let mut studio = Self::open_sqlite_session(durable, model)?;
        studio.whatsapp_link.attach_workspace(root);
        Ok(studio)
    }

    fn open_sqlite_session(
        durable: crate::durable_text::DurableText,
        model: Model,
    ) -> Result<Self, crate::durable_text::OpenError> {
        let mut desktop = desktop::Desktop::default();
        #[cfg(target_os = "linux")]
        if durable.is_workspace() {
            desktop.startup_chat.enable();
        }
        let desktop_preferences =
            desktop::preferences::Sync::new(durable.initial_desktop_preferences()?, &mut desktop);
        let conversation = durable.is_workspace() && model.active_id().is_some();
        Ok(Self {
            durable: Some(durable),
            desktop,
            desktop_preferences: Some(desktop_preferences),
            conversation,
            model,
            ..Self::default()
        })
    }

    fn update_durable(&mut self, ctx: &Context, p: Palette) {
        let Some(durable) = &mut self.durable else {
            return;
        };
        let closing = ctx.input(|i| i.viewport().close_requested());
        #[cfg(target_os = "linux")]
        {
            let mentions = self.model.active_id().filter(|&chat| {
                !closing
                    && !self.starred_sidebar
                    && (self.conversation || ctx.screen_rect().width() >= SPLIT_AT)
                    && self.model.query.trim().is_empty()
                    && !timeline::find_open(ctx, chat)
                    && !durable.linked_find_open()
                    && !durable.history_pending(chat)
                    && durable.context_chat(chat).is_none()
                    && durable.archive_contains(chat, false)
                    && inbox::ordinary_linked_route(ctx, durable, chat)
                    && durable
                        .whatsapp_compose_route(chat)
                        .is_some_and(|route| route.group)
                    && self
                        .whatsapp_link
                        .compose_state(durable, chat)
                        .is_some_and(|state| {
                            !matches!(
                                state,
                                crate::whatsapp_link::ComposeState::OtherAccount
                                    | crate::whatsapp_link::ComposeState::SessionChanging
                                    | crate::whatsapp_link::ComposeState::StorageUnavailable
                            )
                        })
            });
            durable.set_group_mention_view(mentions);
        }
        let pending_before =
            durable.submitting() || durable.image_queue_pending() || durable.reading_waiting();
        durable.update_media(ctx);
        let (reset, poll_again) = durable.poll(&mut self.model, closing && !self.discard_on_close);
        for chat in reset {
            composer::reset_editor(ctx, chat);
            // Clear undo/caret for every acknowledged editor. Only the active
            // one may receive focus, and never steal it from a search.
            if chat == self.model.active {
                ctx.memory_mut(|memory| {
                    if memory.focused().is_none() {
                        memory.request_focus(Id::new(("draft", chat)));
                    }
                });
            }
        }
        if poll_again {
            ctx.request_repaint_after(std::time::Duration::from_millis(24));
        }
        let desktop_pending = self
            .desktop_preferences
            .as_ref()
            .is_some_and(desktop::preferences::Sync::pending);
        let desktop_unsaved = self
            .desktop_preferences
            .as_ref()
            .is_some_and(desktop::preferences::Sync::unsaved);
        let reading_pending = durable.tick_reading_writes(ctx, closing && !self.discard_on_close);
        let pending = durable.submitting()
            || durable.image_queue_pending()
            || desktop_pending
            || reading_pending;
        let unsaved_chat = durable.unsaved_chat(&self.model);
        let has_media_draft = durable.has_media_draft();
        let waiting_to_close = closing && (pending_before || pending);
        if !self.discard_on_close
            && closing
            && (waiting_to_close || unsaved_chat.is_some() || has_media_draft || desktop_unsaved)
        {
            self.close_blocked = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if has_media_draft {
                durable.show_blocked_media_close(ctx);
            }
        }
        let chat = self
            .model
            .active_id()
            .filter(|&chat| self.starred_sidebar || inbox::inbox_scope_allows(ctx, durable, chat));
        let linked = chat.is_some_and(|chat| durable.is_whatsapp_chat(chat));
        #[cfg(target_os = "linux")]
        let linked_status = chat.and_then(|chat| self.whatsapp_link.compose_state(durable, chat));
        #[cfg(target_os = "linux")]
        let linked_status = linked_status.map(crate::whatsapp_link::ComposeState::caption);
        #[cfg(not(target_os = "linux"))]
        let linked_status: Option<&str> = None;
        egui::TopBottomPanel::bottom("studio-text-preview-notice")
            .frame(
                egui::Frame::new()
                    .fill(p.surface)
                    .stroke(Stroke::new(1.0_f32, p.stroke))
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.;
                    let headline = linked_status.unwrap_or(if durable.is_workspace() {
                        "Workspace · Local chats stay on this device"
                    } else {
                        "SQLite preview · No delivery"
                    });
                    ui.label(egui::RichText::new(headline).size(12.5).color(p.muted));
                    if chat.is_some() && !linked {
                        ui.label(
                            egui::RichText::new(durable.drop_hint())
                                .size(12.)
                                .color(p.muted),
                        );
                    }
                    if ctx.screen_rect().width() < 900.0
                        && !durable.image_dialog_open()
                        && !durable.group_dialog_open()
                        && !durable.new_chat_dialog_open()
                        && !durable.message_stars_open()
                        && !durable.forward_dialog_open()
                        && !durable.scoped_editor_open()
                        && !timeline::dialog_open(ctx)
                    {
                        if durable.is_workspace() {
                            self.desktop.compact_appearance(ui, p, !closing);
                        }
                        if durable.is_workspace() && ui.button("New chat").clicked() {
                            durable.open_new_chat_dialog(ctx);
                        } else if ui.button("Local groups").clicked() {
                            durable.open_group_dialog(ctx);
                        }
                    }
                });
                if chat.is_some() && !durable.scoped_editor_open() && !durable.group_info_open() {
                    durable.draft_controls(ui, &mut self.model);
                }
                let reading_notice = chat.and_then(|id| durable.reading_notice(id));
                if let Some(notice) = reading_notice {
                    ui.label(egui::RichText::new(notice).size(12.5).color(p.muted));
                }

                if let Some(options) = &mut self.desktop_preferences {
                    options.notice(ui, &mut self.desktop);
                }
                #[cfg(target_os = "linux")]
                self.desktop.startup_chat.notice(ui, durable, !closing);
                if self.close_blocked && pending {
                    ui.label("Saving locally. Close again when the operation finishes.");
                } else if self.close_blocked {
                    if has_media_draft {
                        ui.label("The PNG caption must be queued or discarded before closing.");
                    } else if let Some(id) = unsaved_chat {
                        ui.label("There are unsaved edits or an unverified queue request.");
                        if Some(id) != chat {
                            let name = self
                                .model
                                .chats
                                .iter()
                                .find(|chat| chat.id == id)
                                .map(|chat| chat.name.clone())
                                .unwrap_or_default();
                            if ui.button(format!("Review {name}")).clicked() {
                                open_saved_chat(ui, &mut self.model, id);
                            }
                        }
                        let label = if durable.uncertain_key(id).is_some() {
                            "Close without verifying local queue"
                        } else {
                            "Close without unsaved edits"
                        };
                        if ui.button(label).clicked() {
                            self.discard_on_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    } else if desktop_unsaved {
                        let label = if self
                            .desktop_preferences
                            .as_ref()
                            .is_some_and(desktop::preferences::Sync::unknown)
                        {
                            "Close without verifying settings"
                        } else {
                            "Close without saving desktop settings"
                        };
                        if ui.button(label).clicked() {
                            self.discard_on_close = true;
                            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                        }
                    } else {
                        ui.label(if reading_notice.is_some() {
                            "You can close now."
                        } else {
                            "Local changes are saved. You can close now."
                        });
                        self.close_blocked = false;
                    }
                }
                if let Some(chat) = chat {
                    if let Some(notice) = durable.notice(chat) {
                        ui.label(notice);
                    }
                    if let Some(key) = durable.uncertain_key(chat) {
                        ui.label(egui::RichText::new(format!("Unverified request: {key}")).weak());
                    }
                    if durable.needs_refresh(chat) && ui.button("Refresh history").clicked() {
                        durable.refresh(chat);
                        ctx.request_repaint();
                    }
                }
            });
    }

    fn local_notice(&mut self, ctx: &Context, p: Palette) {
        let Some(local) = &mut self.local else { return };
        let Some(warning) = local.warning() else {
            return;
        };
        egui::TopBottomPanel::bottom("studio-local-profile-notice")
            .frame(
                egui::Frame::new()
                    .fill(p.tint)
                    .inner_margin(egui::Margin::symmetric(12, 7)),
            )
            .show(ctx, |ui| {
                ui.label(egui::RichText::new(warning).color(p.ink));
                ui.horizontal(|ui| {
                    if local.can_retry_save() && ui.button("Retry save").clicked() {
                        local.flush(&self.model);
                        ctx.request_repaint();
                    }
                    if self.close_blocked && ui.button("Close without saving").clicked() {
                        self.discard_on_close = true;
                        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                    }
                });
            });
    }

    fn save_local(&mut self, ctx: &Context) {
        let Some(local) = &mut self.local else { return };
        let warning = local.warning();
        let was_close_blocked = self.close_blocked;
        if !self.discard_on_close && ctx.input(|i| i.viewport().close_requested()) {
            if !local.flush(&self.model) {
                self.close_blocked = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
        } else if let Some(delay) = local.autosave(&self.model, std::time::Instant::now()) {
            ctx.request_repaint_after(delay);
        }
        if self.close_blocked && local.warning().is_none() {
            self.close_blocked = false;
        }
        if local.warning() != warning || self.close_blocked != was_close_blocked {
            ctx.request_repaint();
        }
    }

    fn back(&mut self, ui: &Ui) {
        ui.memory_mut(|mem| mem.close_popup());
        if let Some(durable) = &mut self.durable {
            durable.cancel_pending_open();
        }
        self.conversation = false;
        ui.ctx().request_repaint();
    }

    pub(crate) fn set_theme(&mut self, choice: ThemeChoice) {
        self.desktop.theme = choice;
    }

    fn leave_starred_sidebar(&mut self) -> bool {
        let was_starred = std::mem::take(&mut self.starred_sidebar);
        if was_starred && let Some(durable) = &mut self.durable {
            durable.leave_starred_rail();
        }
        was_starred
    }

    fn focus_conversation_search(&mut self, ctx: &Context) {
        let all_chats = self.leave_starred_sidebar();
        if let Some(durable) = &mut self.durable {
            durable.cancel_pending_open();
        }
        if all_chats {
            inbox::focus_all_search(ctx);
        } else {
            inbox::focus_search(ctx);
        }
    }

    pub fn show(&mut self, ctx: &Context) {
        self.show_frame(ctx);
        #[cfg(target_os = "linux")]
        {
            let opened = ctx
                .data_mut(|data| {
                    data.remove_temp::<OpenedWorkspaceChat>(Id::new(RECENT_LINKED_SELECTION))
                })
                .filter(|open| {
                    open.view == view_session_id(ctx)
                        && open.selection == selection_generation(ctx)
                        && self.model.active_id() == Some(open.chat)
                });
            if let Some(durable) = &mut self.durable {
                durable.remember_whatsapp_chat(ctx, opened.map(|open| open.chat));
            }
        }
    }

    fn show_frame(&mut self, ctx: &Context) {
        if self.view_session.enter(ctx) {
            #[cfg(target_os = "linux")]
            {
                self.linked_dock.clear_focus();
                self.whatsapp_link.revoke_send_view(ctx);
                self.whatsapp_link.revoke_directory(ctx);
                self.whatsapp_link.reset_linked_notifications(ctx);
                self.whatsapp_link.close();
            }
            // An old draft/receipt may not resume if this Studio re-enters
            // an egui Context after another independently opened Studio.
            if let Some(durable) = &mut self.durable {
                durable.prune_queued_text_edit(ctx, &self.model, false);
                durable.prune_queued_text_cancel(ctx, &self.model, false);
                durable.prune_local_chat_rename(ctx, &self.model, false);
                durable.prune_local_reaction(ctx, &self.model, false);
                durable.prune_workspace_pin_set(ctx, &self.model, false);
                durable.drop_workspace_pin_view();
                durable.revoke_group_info(ctx);
                durable.prune_message_info(ctx, &self.model, false);
                durable.prune_forward_batch(ctx, &self.model, false);
                durable.revoke_pdf_tray(ctx);
                #[cfg(target_os = "linux")]
                {
                    durable.close_linked_find(ctx);
                    durable.close_linked_send_review();
                    durable.set_group_mention_view(None);
                }
            }
            // Retire only pending conversation input from the old instance.
            ctx.data_mut(|data| data.remove::<u64>(Id::new("open-chat")));
            command_palette::discard_view_session(ctx);
            timeline::discard_view_session(ctx);
        }
        #[cfg(target_os = "linux")]
        {
            if ctx.input(|input| input.viewport().close_requested()) {
                self.linked_dock.clear_focus();
                self.whatsapp_link.revoke_send_view(ctx);
                self.whatsapp_link.revoke_directory(ctx);
                self.whatsapp_link.reset_linked_notifications(ctx);
                self.whatsapp_link.close();
                if let Some(durable) = &mut self.durable {
                    durable.close_linked_find(ctx);
                    durable.close_linked_send_review();
                    durable.cancel_linked_quote_jump();
                }
            } else {
                #[cfg(feature = "voice-playback")]
                self.whatsapp_link
                    .prune_voice_playback(ctx, self.durable.as_ref(), &self.model);
                if let Some(durable) = &mut self.durable {
                    self.whatsapp_link.pump(ctx, durable, &mut self.model);
                    #[cfg(feature = "voice-playback")]
                    self.whatsapp_link
                        .prune_voice_playback(ctx, Some(durable), &self.model);
                    if durable.linked_find_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        let sender_epoch = self
                            .model
                            .active_id()
                            .and_then(|chat| self.whatsapp_link.group_sender_epoch(durable, chat));
                        durable.linked_find_cover(ctx, &mut self.model, sender_epoch);
                        return;
                    }
                    durable.retire_linked_find();
                    if durable.linked_send_review_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        durable.linked_send_review_cover(ctx, &self.model);
                        return;
                    }
                    durable.retire_linked_send_review();
                    if self.whatsapp_link.download_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        // Process local dismiss/escape before crossing the
                        // mode's next pipe or file-publication boundary.
                        self.whatsapp_link.show_download(ctx, durable, &self.model);
                        self.whatsapp_link.pump_download(ctx, durable, &self.model);
                        return;
                    }
                    self.whatsapp_link.pump_download(ctx, durable, &self.model);
                    if self.whatsapp_link.contact_about_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_contact_about(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.recent_calls_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_recent_calls(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.saved_unread_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_saved_unread(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.content_share_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_content_share(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.saved_link_preview_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_saved_link_preview(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.saved_location_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_saved_location(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.contact_card_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_contact_card(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.shared_media_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_shared_media(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.group_info_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_group_info(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.poll_vote_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link.show_poll_vote(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.delete_for_me_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_delete_for_me(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.read_receipt_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_read_receipt(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.group_receipts_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_group_receipts(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.linked_own_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_linked_own(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.linked_reaction_details_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_linked_reaction_details(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.linked_reaction_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_linked_reaction(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.linked_star_action_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_linked_star_action(ctx, durable, &self.model);
                        return;
                    }
                    if self.whatsapp_link.linked_stars_open() {
                        egui::CentralPanel::default()
                            .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                            .show(ctx, |_| {});
                        self.whatsapp_link
                            .show_linked_stars(ctx, durable, &self.model);
                        return;
                    }
                }
                if self.whatsapp_link.linked_notifications_open()
                    && let Some(durable) = &mut self.durable
                {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                        .show(ctx, |ui| {
                            if let Some(chat) = self.whatsapp_link.show_linked_notifications(
                                ctx,
                                durable,
                                &self.model,
                            ) {
                                self.starred_sidebar = false;
                                durable.leave_starred_rail();
                                durable.clear_history_view();
                                open_saved_chat(ui, &mut self.model, chat);
                                self.conversation = true;
                            }
                        });
                    return;
                }
                if self.whatsapp_link.observed_inbox_open()
                    && let Some(durable) = &mut self.durable
                {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                        .show(ctx, |ui| {
                            if let Some(chat) = self.whatsapp_link.show_observed_inbox(ctx, durable)
                            {
                                self.starred_sidebar = false;
                                durable.leave_starred_rail();
                                durable.clear_history_view();
                                open_saved_chat(ui, &mut self.model, chat);
                                self.conversation = true;
                            }
                        });
                    return;
                }
                if self.whatsapp_link.directory_open()
                    && let Some(durable) = &mut self.durable
                {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                        .show(ctx, |ui| {
                            if let Some(contact) = self.whatsapp_link.show_directory(ctx, durable) {
                                let chat = durable
                                    .attach_opened_whatsapp_contact(&mut self.model, contact);
                                self.starred_sidebar = false;
                                durable.leave_starred_rail();
                                durable.clear_history_view();
                                open_saved_chat(ui, &mut self.model, chat);
                                inbox::reveal_local_chat(ctx, chat);
                                self.conversation = true;
                                // Open the known chat; choosing to write
                                // is a distinct action in its linked dock.
                                ctx.request_repaint();
                            }
                        });
                    return;
                }
                if self.whatsapp_link.send_modal_open()
                    && let Some(durable) = &self.durable
                {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                        .show(ctx, |_| {});
                    self.whatsapp_link.show_send(ctx, &self.model, durable);
                    return;
                }
                if self.whatsapp_link.is_open() {
                    egui::CentralPanel::default()
                        .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                        .show(ctx, |_| {});
                    self.whatsapp_link.show(ctx, self.durable.as_ref());
                    return;
                }
            }
        }
        let desktop_mode = self.durable.is_some() && ctx.screen_rect().width() >= 900.0;
        if !desktop_mode {
            self.desktop.dragging = false;
            self.leave_starred_sidebar();
        }
        let ordinary_visible =
            !self.starred_sidebar && (self.conversation || ctx.screen_rect().width() >= SPLIT_AT);
        if let Some(durable) = &mut self.durable {
            durable.prune_workspace_pin_set(ctx, &self.model, ordinary_visible);
            durable.prune_message_info(ctx, &self.model, ordinary_visible);
            durable.prune_forward_batch(ctx, &self.model, ordinary_visible);
            durable.prune_pdf_tray(ctx, &self.model, ordinary_visible);
            if durable.pdf_tray_open() {
                // An owned, inert cover: no conversation scroll/restore,
                // composer, unread, command palette or secondary drop route.
                durable.show_pdf_tray_cover(ctx, palette(self.model.dark));
                return;
            }
            if durable.is_workspace() {
                crate::durable_text::pdf_tray::discard_pdf_outside_tray(ctx);
            }
            if let Some(visit) = durable.tick_workspace_pin(ctx, &self.model, ordinary_visible) {
                // Draw a distinct read-only cover. Do not run the ordinary
                // timeline at all: even its disabled draw takes jump/prepend,
                // and an ineligible reading plan cancels a pending restore.
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE.fill(palette(self.model.dark).canvas))
                    .show(ctx, |_| {});
                durable.revoke_group_info(ctx);
                durable.prune_message_info(ctx, &self.model, false);
                durable.prune_forward_batch(ctx, &self.model, false);
                durable.paint_workspace_pin_cover(ctx, visit);
                return;
            }
            if durable.message_info_open() {
                // An actual metadata modal on an inert canvas, before
                // ordinary timeline, reading restore, draft or raw inputs.
                durable.show_message_info_cover(ctx, palette(self.model.dark));
                return;
            }
            if durable.workspace_forward_batch_open() {
                durable.show_forward_batch_cover(ctx, palette(self.model.dark));
                return;
            }
        }
        if let (Some(durable), Some(options)) = (&self.durable, &mut self.desktop_preferences) {
            options.poll(
                durable,
                &mut self.desktop,
                ctx,
                ctx.input(|i| i.viewport().close_requested()) && !self.discard_on_close,
                self.discard_on_close,
            );
        }
        if desktop_mode
            || self
                .durable
                .as_ref()
                .is_some_and(|durable| durable.is_workspace())
        {
            self.model.dark = self.desktop.sync_theme(ctx);
        }
        let rendered_theme = (self.model.dark, desktop_mode);
        if self.theme != Some(rendered_theme) {
            apply_theme(ctx, self.model.dark, desktop_mode);
            self.theme = Some(rendered_theme);
        }
        let p = palette(self.model.dark);
        if let Some(durable) = &mut self.durable {
            durable.prune_queued_text_edit(ctx, &self.model, ordinary_visible);
            durable.prune_queued_text_cancel(ctx, &self.model, ordinary_visible);
            durable.prune_local_chat_rename(ctx, &self.model, ordinary_visible);
            durable.prune_local_reaction(ctx, &self.model, ordinary_visible);
        }
        self.local_notice(ctx, p);
        self.update_durable(ctx, p);
        if self.model.active_id().is_none() {
            self.conversation = false;
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(p.surface))
            .show(ctx, |ui| {
                let screen = ui.available_rect_before_wrap();
                if screen.height() <= HEADER || screen.width() <= 0.0 {
                    return;
                }
                let split = screen.width() >= SPLIT_AT;
                let selection = selection_generation(ctx);
                let selected = self.model.active_id();
                if let Some(durable) = &mut self.durable {
                    durable.remember_new_chat_focus(ctx);
                    let visible = (split || self.conversation) && selected.is_some();
                    durable.prune_queued_text_edit(
                        ctx,
                        &self.model,
                        visible && !self.starred_sidebar,
                    );
                    durable.prune_queued_text_cancel(
                        ctx,
                        &self.model,
                        visible && !self.starred_sidebar,
                    );
                    if let Some(chat) = selected.filter(|_| visible) {
                        durable.update_message_stars(ctx, chat, selection, None);
                    } else {
                        durable.leave_message_stars_view();
                    }
                    durable.poll_forward_text(ctx, &self.model, visible);
                }
                let message_menu = self.durable.is_some()
                    && selected
                        .is_some_and(|id| timeline::durable_message_menu_open(ctx, id, selection));
                let new_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|session| session.new_chat_dialog_open());
                let group_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|session| session.group_dialog_open());
                let edit_dialog = timeline::dialog_open(ctx);
                let star_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|session| session.message_stars_open());
                let forward_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|session| session.forward_dialog_open());
                let scoped_editor_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|store| store.scoped_editor_open());
                let palette_was_open = command_palette::is_open(ctx);
                if (split || self.conversation)
                    && !palette_was_open
                    && !edit_dialog
                    && !group_dialog
                    && !new_dialog
                    && !star_dialog
                    && !forward_dialog
                    && !scoped_editor_dialog
                    && !message_menu
                    && (self.starred_sidebar || !inbox::linked_only_route(ctx))
                    && let Some(chat) = selected
                    && let Some(durable) = &mut self.durable
                    && !durable.is_whatsapp_chat(chat)
                {
                    durable.media_drop(ctx, chat);
                }
                let media_dialog = self
                    .durable
                    .as_ref()
                    .is_some_and(|session| session.image_dialog_open());
                // Existing dialogs own keyboard and Escape when acquiring or
                // maintaining a pending edit, PNG, or group interaction.
                let foreign_dialog = edit_dialog
                    || media_dialog
                    || group_dialog
                    || new_dialog
                    || star_dialog
                    || forward_dialog
                    || scoped_editor_dialog;
                if new_dialog && let Some(durable) = &mut self.durable {
                    let available = !(media_dialog
                        || group_dialog
                        || edit_dialog
                        || star_dialog
                        || forward_dialog
                        || scoped_editor_dialog
                        || palette_was_open);
                    durable.new_chat_dialog(ui, &mut self.model, available);
                }
                let command = command_palette::show(
                    ctx,
                    &self.model,
                    p,
                    self.durable.is_some() && !foreign_dialog && !message_menu,
                    |id| {
                        self.durable.as_ref().is_some_and(|session| {
                            session.archive_contains(id, false)
                                && (self.starred_sidebar
                                    || inbox::inbox_discovery_allows(ctx, session, id))
                        })
                    },
                );
                let palette_owns_input =
                    palette_was_open || command.is_some() || command_palette::is_open(ctx);
                let dialog_open = foreign_dialog || palette_owns_input;
                let input_owned = dialog_open || message_menu;
                match command {
                    Some(command_palette::Action::OpenChat(chat)) => {
                        self.leave_starred_sidebar();
                        if let Some(durable) = &mut self.durable {
                            durable.cancel_pending_open();
                        }
                        open_saved_chat(ui, &mut self.model, chat);
                        if self.model.active_id() == Some(chat) {
                            if !self
                                .durable
                                .as_ref()
                                .is_some_and(|store| store.is_whatsapp_chat(chat))
                            {
                                command_palette::focus_after_layout(ctx, Id::new(("draft", chat)));
                            }
                            self.conversation = true;
                        }
                    }
                    Some(command_palette::Action::FocusGlobalSearch) => {
                        self.back(ui);
                        self.focus_conversation_search(ctx);
                    }
                    Some(command_palette::Action::FocusActiveSearch) => {
                        if let Some(chat) = self.model.active_id().filter(|&chat| {
                            self.starred_sidebar
                                || self
                                    .durable
                                    .as_ref()
                                    .is_none_or(|store| inbox::inbox_scope_allows(ctx, store, chat))
                        }) {
                            self.conversation = true;
                            timeline::focus_search(ctx, chat);
                        }
                    }
                    None => {}
                }
                if input_owned {
                    // Global inbox shortcuts must not move focus or switch
                    // chats out from under an uncommitted message edit.
                    ui.input_mut(|input| {
                        input.consume_key(Modifiers::COMMAND, Key::K);
                        if media_dialog
                            || group_dialog
                            || new_dialog
                            || star_dialog
                            || forward_dialog
                            || scoped_editor_dialog
                            || message_menu
                        {
                            input.consume_key(Modifiers::COMMAND, Key::F);
                            input.consume_key(Modifiers::CTRL, Key::Period);
                        }
                        input.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab);
                        input.consume_key(Modifiers::CTRL, Key::Tab);
                    });
                }

                if self.starred_sidebar
                    && !input_owned
                    && ui.input_mut(|input| input.consume_key(Modifiers::COMMAND, Key::K))
                {
                    self.focus_conversation_search(ctx);
                }

                if !split
                    && self.conversation
                    && !input_owned
                    && ui.input_mut(|input| {
                        input.consume_key(Modifiers::ALT, Key::ArrowLeft)
                            || input.events.iter().any(|event| {
                                matches!(event,
                                egui::Event::Key { key: Key::K, pressed: true, modifiers, .. }
                                    if modifiers.matches_exact(Modifiers::COMMAND))
                            })
                    })
                {
                    // Leave Ctrl+K unconsumed: the now visible inbox handles focus.
                    self.back(ui);
                }
                let (list, chat) = if desktop_mode {
                    let rail = Rect::from_min_max(
                        screen.min,
                        pos2(screen.left() + desktop::RAIL, screen.bottom()),
                    );
                    let (route, theme) = self.desktop.rail(
                        ui,
                        rail,
                        p,
                        self.model.dark,
                        self.starred_sidebar,
                        !input_owned,
                    );
                    match route {
                        Some(desktop::RailNav::Chats) => self.focus_conversation_search(ctx),
                        Some(desktop::RailNav::Starred) if !self.starred_sidebar => {
                            if let Some(durable) = &mut self.durable {
                                durable.enter_starred_rail();
                                self.starred_sidebar = true;
                                ctx.request_repaint();
                            }
                        }
                        _ => {}
                    }
                    if let Some(theme) = theme {
                        self.set_theme(theme);
                    }
                    #[cfg(target_os = "linux")]
                    if let Some(caption) = self.whatsapp_link.connection_caption() {
                        let target = Rect::from_center_size(
                            pos2(rail.center().x, rail.bottom() - 84.0),
                            vec2(44.0, 28.0),
                        );
                        let response = ui
                            .add_enabled_ui(!input_owned, |ui| {
                                ui.put(target, desktop::history_button("Link", p))
                            })
                            .inner
                            .on_hover_text(caption.description);
                        response.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                !input_owned,
                                caption.description,
                            )
                        });
                        ui.painter().text(
                            pos2(target.center().x, target.bottom() + 3.0),
                            egui::Align2::CENTER_TOP,
                            caption.short,
                            FontId::proportional(9.0),
                            if caption.connected { p.accent } else { p.muted },
                        );
                        if response.clicked() {
                            self.whatsapp_link.open(ctx);
                            return;
                        }
                    }
                    #[cfg(target_os = "linux")]
                    if self.whatsapp_link.directory_available() {
                        let target = Rect::from_center_size(
                            pos2(rail.center().x, rail.bottom() - 120.0),
                            vec2(42.0, 30.0),
                        );
                        let new = ui
                            .add_enabled_ui(!input_owned, |ui| {
                                ui.put(target, desktop::history_button("New", p))
                            })
                            .inner
                            .on_hover_text("New WhatsApp chat (Ctrl+N)");
                        new.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                !input_owned,
                                "New WhatsApp chat (Ctrl+N)",
                            )
                        });
                        let clicked = new.clicked();
                        // Scope the shortcut to this actual linked rail action. A focused
                        // editor, popup, or in-progress linked draft retains its input.
                        let shortcut = !clicked
                            && new.enabled()
                            && rail.contains_rect(new.rect)
                            && ui.is_rect_visible(new.rect)
                            && !self.whatsapp_link.send_open()
                            && ui.input(|input| input.key_pressed(Key::N))
                            && !ui.memory(|memory| {
                                memory.any_popup_open() || memory.top_modal_layer().is_some()
                            })
                            && !ui.memory(|memory| memory.focused()).is_some_and(|id| {
                                egui::text_edit::TextEditState::load(ctx, id).is_some()
                            })
                            && ui.input_mut(|input| {
                                if !input.focused
                                    || input.viewport().close_requested()
                                    || input.pointer.any_pressed()
                                    || input.pointer.any_released()
                                    || input.key_pressed(Key::Tab)
                                    || input.events.iter().any(|event| {
                                        matches!(
                                            event,
                                            egui::Event::Ime(_)
                                                | egui::Event::Text(_)
                                                | egui::Event::Paste(_)
                                        )
                                    })
                                {
                                    return false;
                                }
                                let mut fresh = false;
                                input.events.retain(|event| {
                                    if let egui::Event::Key {
                                        key: Key::N,
                                        pressed: true,
                                        repeat,
                                        modifiers,
                                        ..
                                    } = event
                                        && modifiers.matches_exact(Modifiers::CTRL)
                                        && !modifiers.mac_cmd
                                    {
                                        fresh |= !*repeat;
                                        false
                                    } else {
                                        true
                                    }
                                });
                                fresh
                            });
                        if clicked || shortcut {
                            self.whatsapp_link.begin_directory(ctx);
                            return;
                        }
                    }
                    let (list, chat) = self.desktop.sidebar_rects(ui, screen, p, !input_owned);
                    (Some(list), Some(chat))
                } else {
                    panes(screen, self.conversation)
                };
                let mut toggle_theme = false;
                if let Some(rect) = list {
                    let (top, body) = rect.split_top_bottom_at_y(rect.top() + HEADER);
                    let mut header = child(ui, "brand", top);
                    if desktop_mode {
                        desktop::header(
                            &header,
                            p,
                            if self.starred_sidebar {
                                "Starred"
                            } else {
                                "Chats"
                            },
                        );
                        if !self.starred_sidebar
                            && !inbox::linked_only_route(ctx)
                            && let Some(durable) = &mut self.durable
                        {
                            let center = top.right_center() - vec2(61.0, 0.0);
                            let target = Rect::from_center_size(center, vec2(96.0, 28.0));
                            let new_chat = Rect::from_center_size(
                                top.right_center() - vec2(153.0, 0.0),
                                vec2(72.0, 28.0),
                            );
                            if header
                                .add_enabled_ui(!input_owned, |ui| {
                                    ui.put(new_chat, desktop::history_button("New chat", p))
                                })
                                .inner
                                .clicked()
                            {
                                durable.open_new_chat_dialog(ctx);
                            }
                            if header
                                .add_enabled_ui(!input_owned, |ui| {
                                    ui.put(target, desktop::history_button("Local groups", p))
                                })
                                .inner
                                .clicked()
                            {
                                durable.open_group_dialog(ctx);
                            }
                        }
                    } else {
                        let (label, preview_toggle) = match self.durable.as_ref() {
                            Some(durable) if durable.is_workspace() => ("Workspace", false),
                            Some(_) => ("Text preview", true),
                            None => ("Local preview", true),
                        };
                        toggle_theme =
                            brand_header(&mut header, self.model.dark, p, label, preview_toggle);
                        #[cfg(target_os = "linux")]
                        if let Some(caption) = self.whatsapp_link.connection_caption() {
                            let interactive = !input_owned
                                && !self.whatsapp_link.send_open()
                                && !ctx.memory(|memory| {
                                    memory.any_popup_open() || memory.top_modal_layer().is_some()
                                })
                                && !ctx.memory(|memory| memory.focused()).is_some_and(|id| {
                                    egui::text_edit::TextEditState::load(ctx, id).is_some()
                                })
                                && ctx.input(|input| {
                                    input.focused
                                        && !input.viewport().close_requested()
                                        && !input.raw.events.iter().any(|event| {
                                            matches!(
                                                event,
                                                egui::Event::Ime(_)
                                                    | egui::Event::Text(_)
                                                    | egui::Event::Paste(_)
                                            )
                                        })
                                });
                            let target = Rect::from_center_size(
                                top.right_center() - vec2(56.0, 7.0),
                                vec2(80.0, 28.0),
                            );
                            let response = header
                                .add_enabled_ui(interactive, |ui| {
                                    ui.put(target, desktop::history_button("WhatsApp", p))
                                })
                                .inner
                                .on_hover_text(caption.description);
                            response.widget_info(|| {
                                egui::WidgetInfo::labeled(
                                    egui::WidgetType::Button,
                                    interactive,
                                    caption.description,
                                )
                            });
                            if interactive && response.has_focus() {
                                header.painter().rect_stroke(
                                    response.rect,
                                    8,
                                    Stroke::new(1.4_f32, p.accent),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            header.painter().text(
                                pos2(target.center().x, target.bottom() + 3.0),
                                egui::Align2::CENTER_TOP,
                                caption.short,
                                FontId::proportional(9.0),
                                if caption.connected { p.accent } else { p.muted },
                            );
                            if interactive
                                && !ctx.input(|input| input.pointer.any_down())
                                && crate::whatsapp_link::fresh_link_activation(ctx, &response)
                            {
                                self.whatsapp_link.open(ctx);
                                return;
                            }
                        }
                    }
                    let mut pane = child(
                        ui,
                        if self.starred_sidebar {
                            "starred"
                        } else {
                            "inbox"
                        },
                        body,
                    );
                    if let Some(durable) = &mut self.durable {
                        if self.starred_sidebar {
                            let interactive = !input_owned
                                && !ctx.memory(|memory| memory.any_popup_open())
                                && !starred_open_interrupted(ctx, body, self.model.active_id());
                            let mut padded =
                                child(&mut pane, "starred-list", body.shrink2(vec2(20., 0.)));
                            #[cfg(target_os = "linux")]
                            if self.whatsapp_link.can_open_linked_account_stars(durable) {
                                let button = padded.add_enabled(
                                    interactive,
                                    egui::Button::new("Starred on WhatsApp…"),
                                );
                                if crate::whatsapp_link::fresh_link_activation(ctx, &button) {
                                    self.whatsapp_link.open_linked_account_stars(ctx, durable);
                                    // Do not dispatch a local-star action on this frame.
                                    return;
                                }
                            }
                            durable.show_starred_rail(&mut padded, &mut self.model, interactive);
                        } else {
                            #[cfg(target_os = "linux")]
                            {
                                enum LinkedInboxAction {
                                    NewChat,
                                    ObservedSettings,
                                    Notifications,
                                }
                                let compact_directory =
                                    !desktop_mode && self.whatsapp_link.directory_available();
                                let linked_inbox = self.whatsapp_link.observed_inbox_available();
                                let notices = self.whatsapp_link.linked_notifications_available();
                                if compact_directory || linked_inbox || notices {
                                    let action = pane
                                        .indent("linked-inbox-entry", |ui| {
                                            ui.horizontal_wrapped(|ui| {
                                                if compact_directory {
                                                    // The desktop rail is absent here. Use its
                                                    // same saved-contact picker, not local setup.
                                                    let available = !input_owned
                                                        && !self.whatsapp_link.send_open()
                                                        && !ctx.memory(|memory| {
                                                            memory.any_popup_open()
                                                                || memory
                                                                    .top_modal_layer()
                                                                    .is_some()
                                                        })
                                                        && !ctx.memory(|memory| memory.focused())
                                                            .is_some_and(|id| {
                                                                egui::text_edit::TextEditState::load(
                                                                    ctx, id,
                                                                ).is_some()
                                                            })
                                                        && ctx.input(|input| {
                                                            input.focused
                                                                && !input.viewport().close_requested()
                                                                && !input.raw.events.iter().any(|event| {
                                                                    matches!(
                                                                        event,
                                                                        egui::Event::Ime(_)
                                                                            | egui::Event::Text(_)
                                                                            | egui::Event::Paste(_)
                                                                    )
                                                                })
                                                        });
                                                    let new = ui.add_enabled(
                                                        available,
                                                        egui::Button::new("New WhatsApp chat…"),
                                                    );
                                                    if ui.is_rect_visible(new.rect)
                                                        && crate::whatsapp_link::fresh_link_activation(ctx, &new)
                                                    {
                                                        return Some(LinkedInboxAction::NewChat);
                                                    }
                                                }
                                                if linked_inbox
                                                    && ui
                                                        .add_enabled(
                                                            !input_owned,
                                                            egui::Button::new(
                                                                "Observed WhatsApp settings…",
                                                            ),
                                                        )
                                                        .clicked()
                                                {
                                                    return Some(
                                                        LinkedInboxAction::ObservedSettings,
                                                    );
                                                }
                                                if notices {
                                                    let count = self
                                                        .whatsapp_link
                                                        .linked_notification_count();
                                                    let label = if count == 0 {
                                                        "Linked notifications".into()
                                                    } else {
                                                        format!("Linked notifications · {count}")
                                                    };
                                                    if ui
                                                        .add_enabled(
                                                            !input_owned,
                                                            egui::Button::new(label),
                                                        )
                                                        .clicked()
                                                    {
                                                        return Some(
                                                            LinkedInboxAction::Notifications,
                                                        );
                                                    }
                                                }
                                                None
                                            })
                                            .inner
                                        })
                                        .inner;
                                    if let Some(action) = action {
                                        match action {
                                            LinkedInboxAction::NewChat => {
                                                self.whatsapp_link.begin_directory(ctx)
                                            }
                                            LinkedInboxAction::ObservedSettings => self
                                                .whatsapp_link
                                                .begin_observed_inbox(ctx, durable),
                                            LinkedInboxAction::Notifications => {
                                                self.whatsapp_link.begin_linked_notifications(ctx)
                                            }
                                        }
                                        return;
                                    }
                                }
                            }
                            inbox::show_durable(&mut pane, &mut self.model, durable, !input_owned);
                        }
                    } else {
                        inbox::show(&mut pane, &mut self.model);
                    }
                }
                let linked_only = !self.starred_sidebar && inbox::linked_only_route(ctx);
                let has_selection = self.model.active_id().is_some_and(|id| {
                    !linked_only
                        || self
                            .durable
                            .as_ref()
                            .is_some_and(|store| inbox::inbox_scope_allows(ctx, store, id))
                });
                #[cfg(target_os = "linux")]
                if let Some(durable) = &mut self.durable
                    && durable.poll_linked_quote_jump(
                        ctx,
                        &mut self.model,
                        !input_owned && has_selection && !self.starred_sidebar && chat.is_some(),
                    )
                {
                    ctx.request_repaint_after(std::time::Duration::from_millis(24));
                }
                if (!linked_only || has_selection)
                    && !star_dialog
                    && !forward_dialog
                    && !scoped_editor_dialog
                    && !message_menu
                    && let Some(durable) = &mut self.durable
                {
                    if durable.poll_history_view(&mut self.model) {
                        ctx.request_repaint_after(std::time::Duration::from_millis(24));
                    }
                    if let Some(chat) = durable.take_viewport_restore() {
                        timeline::preserve_earlier_scroll(ctx, chat);
                    }
                }
                if let Some(rect) = chat.filter(|_| linked_only && !has_selection) {
                    ui.painter().rect_filled(rect, 0, p.canvas);
                    if !split && !input_owned {
                        let (top, _) = rect.split_top_bottom_at_y(rect.top() + HEADER);
                        if back_button(ui, top, p) {
                            self.back(ui);
                        }
                    }
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        "Choose a saved WhatsApp chat",
                        FontId::proportional(15.0),
                        p.muted,
                    );
                } else if let Some(rect) = chat.filter(|_| !has_selection)
                    && let Some(durable) = &mut self.durable
                {
                    match workspace_empty(ui, rect, p, self.model.chats.is_empty(), !input_owned) {
                        EmptyAction::NewChat => {
                            self.starred_sidebar = false;
                            durable.leave_starred_rail();
                            durable.open_new_chat_dialog(ctx);
                        }
                        EmptyAction::Groups => {
                            self.starred_sidebar = false;
                            durable.leave_starred_rail();
                            durable.open_group_dialog(ctx);
                        }
                        EmptyAction::None => {}
                    }
                }
                if let Some(rect) = chat.filter(|_| has_selection) {
                    ui.painter().rect_filled(rect, 0, p.canvas);
                    let (mut top, body) = rect.split_top_bottom_at_y(rect.top() + HEADER);
                    #[cfg(target_os = "linux")]
                    if !input_owned
                        && !self.starred_sidebar
                        && let Some(color) = self.durable.as_ref().and_then(|durable| {
                            self.whatsapp_link
                                .shared_backdrop(ctx, durable, &self.model)
                        })
                    {
                        ui.painter().rect_filled(body, 0, color);
                    }
                    ui.painter().rect_filled(top, 0, p.surface);
                    if !split {
                        if !input_owned && back_button(ui, top, p) {
                            self.back(ui);
                        }
                        top.min.x += 50.0;
                    }
                    #[cfg(target_os = "linux")]
                    let activity = if !input_owned && !self.starred_sidebar {
                        self.durable.as_ref().and_then(|durable| {
                            self.whatsapp_link
                                .chat_activity(ctx, durable, self.model.active)
                        })
                    } else {
                        None
                    };
                    #[cfg(not(target_os = "linux"))]
                    let activity = None;
                    #[cfg(target_os = "linux")]
                    let direct_timer = if !input_owned && !self.starred_sidebar {
                        self.durable.as_ref().and_then(|durable| {
                            self.whatsapp_link
                                .observed_direct_timer(ctx, durable, &self.model)
                        })
                    } else {
                        None
                    };
                    #[cfg(not(target_os = "linux"))]
                    let direct_timer = None;
                    timeline::header(
                        &mut child(ui, "identity", top),
                        &mut self.model,
                        self.durable.as_mut(),
                        input_owned,
                        !self.starred_sidebar,
                        activity,
                        direct_timer,
                    );
                    #[cfg(target_os = "linux")]
                    if self.durable.as_ref().is_some_and(|durable| {
                        durable.linked_find_open() || durable.linked_send_review_open()
                    }) {
                        return;
                    }
                    if self
                        .durable
                        .as_ref()
                        .is_some_and(|durable| durable.pdf_tray_open())
                    {
                        // The chat menu acquired the tray in this frame. Even
                        // disabled timeline rendering can consume scroll or
                        // restore state, so stop before the lower pane.
                        return;
                    }
                    let mut body = if desktop_mode {
                        desktop::reading_lane(body)
                    } else {
                        body
                    };
                    if let Some(durable) = &mut self.durable
                        && durable.workspace_pin_layout(ctx, &self.model, !self.starred_sidebar)
                        && body.height() > crate::durable_text::workspace_message_pin::BANNER_HEIGHT
                    {
                        let (strip, messages) = body.split_top_bottom_at_y(
                            body.top() + crate::durable_text::workspace_message_pin::BANNER_HEIGHT,
                        );
                        let mut pin =
                            child(ui, "workspace-local-pin", strip.shrink2(vec2(12., 3.)));
                        if let Some(visit) =
                            durable.workspace_pin_visit(ctx, &self.model, !self.starred_sidebar)
                            && let Some(expected) = durable.workspace_pin_banner(
                                &mut pin,
                                &self.model,
                                visit,
                                !input_owned,
                            )
                        {
                            durable.begin_workspace_pin_set(
                                ctx,
                                &self.model,
                                !self.starred_sidebar,
                                crate::durable_text::workspace_pin_set::PinRequest::Clear(expected),
                            );
                        }
                        body = messages;
                    }
                    if let Some(durable) = &mut self.durable {
                        let active = self.model.active;
                        let notice = durable.history_notice(active);
                        let earlier = durable.earlier_control(self.model.selected());
                        if notice.is_some() || earlier.is_some() {
                            let (strip, messages) = body.split_top_bottom_at_y(body.top() + 38.0);
                            if !desktop_mode {
                                ui.painter().rect_filled(strip, 0, p.surface);
                            }
                            let button = |label| {
                                if desktop_mode {
                                    desktop::history_button(label, p)
                                } else {
                                    egui::Button::new(label)
                                }
                            };
                            let mut label =
                                child(ui, "search-history", strip.shrink2(vec2(12., 4.)));
                            label.horizontal_centered(|ui| {
                                if durable.context_chat(active).is_some()
                                    && ui
                                        .add_enabled(
                                            !durable.history_pending(active)
                                                && !durable.scoped_editor_open(),
                                            button("Return to latest"),
                                        )
                                        .clicked()
                                {
                                    durable.return_latest(active);
                                    ctx.request_repaint();
                                }
                                if matches!(earlier, Some(Ok(())))
                                    && ui
                                        .add_enabled(
                                            !durable.history_pending(active)
                                                && !durable.scoped_editor_open(),
                                            button("Load earlier messages"),
                                        )
                                        .clicked()
                                {
                                    durable.load_earlier(self.model.selected());
                                    ctx.request_repaint();
                                }
                                let stop = earlier.and_then(Result::err);
                                let label = match (notice, stop) {
                                    (Some(mode), Some(stop)) => Some(format!("{mode} · {stop}")),
                                    (Some(text), None) | (None, Some(text)) => {
                                        Some(text.to_owned())
                                    }
                                    _ => None,
                                };
                                if let Some(label) = label {
                                    ui.add(
                                        egui::Label::new(egui::RichText::new(label).color(p.muted))
                                            .truncate(),
                                    );
                                }
                            });
                            body = messages;
                        }
                    }
                    let height = composer::height(&self.model);
                    #[cfg(target_os = "linux")]
                    let height = if self
                        .durable
                        .as_ref()
                        .is_some_and(|store| store.is_whatsapp_chat(self.model.active))
                    {
                        if self.whatsapp_link.inline_send_open(self.model.active) {
                            linked_composer::INLINE_HEIGHT
                        } else {
                            linked_composer::HEIGHT
                        }
                    } else {
                        height
                    };
                    let height = height.clamp(0.0, body.height());
                    let (messages, input) = body.split_top_bottom_at_y(body.bottom() - height);
                    let mut viewport = child(ui, "messages", messages);
                    if let Some(durable) = &mut self.durable {
                        let chat = self.model.active;
                        let selection = selection_generation(ctx);
                        durable.update_message_stars(ctx, chat, selection, None);
                        let live_dialog = dialog_open
                            || durable.image_dialog_open()
                            || durable.group_dialog_open()
                            || durable.new_chat_dialog_open()
                            || durable.message_stars_open()
                            || durable.forward_dialog_open()
                            || durable.scoped_editor_open();
                        if live_dialog {
                            viewport.disable();
                        }
                        let ordinary_timeline = !live_dialog
                            && !self.starred_sidebar
                            && self.model.query.trim().is_empty()
                            && !timeline::find_open(ctx, chat)
                            && !ctx.input(|input| input.viewport().close_requested());
                        let eligible = !input_owned && ordinary_timeline;
                        // Opening a message menu intentionally locks the underlying
                        // workspace. Its own rows still need fresh capability checks
                        // on later frames: they cannot activate on the opening frame.
                        // Keep capture, reading, polls and inline jumps on eligible.
                        #[cfg(target_os = "linux")]
                        let linked_menu_eligible = eligible
                            || (message_menu
                                && ordinary_timeline
                                && ctx.input(|i| i.focused)
                                && timeline::durable_message_menu_open(ctx, chat, selection));
                        let ordinary_visible = !self.starred_sidebar;
                        let forward_batch_visit = if !live_dialog {
                            durable.prepare_forward_batch_menu(ctx, &self.model, ordinary_visible)
                        } else {
                            None
                        };
                        let message_info_visit = if !live_dialog {
                            // Check settledness before ordinary keyboard/pointer
                            // handling can clear an opening reading restore.
                            durable.prepare_message_info_menu(ctx, &self.model, ordinary_visible)
                        } else {
                            None
                        };
                        #[cfg(target_os = "linux")]
                        let linked_keyboard = linked_menu_eligible
                            && !durable.history_pending(chat)
                            && !self.whatsapp_link.send_open()
                            && !durable.linked_date_open(chat)
                            && durable.workspace_pin_reading_settled(chat, selection);
                        #[cfg(not(target_os = "linux"))]
                        let linked_keyboard = false;
                        let plan = durable.prepare_reading_view(
                            ctx,
                            &self.model,
                            eligible,
                            timeline::reading_interaction(ctx, messages)
                                || self.model.jump_to.is_some(),
                        );
                        let capture = eligible && !durable.history_pending(chat);
                        let may_change_queue = !live_dialog
                            && durable.may_edit_latest_text(
                                ctx,
                                &self.model,
                                !self.starred_sidebar,
                            )
                            && durable.may_cancel_latest_text(
                                ctx,
                                &self.model,
                                !self.starred_sidebar,
                            );
                        let workspace_pin_visit =
                            if !live_dialog && durable.workspace_pin_set_can_open() {
                                durable.workspace_pin_menu_visit(ctx, &self.model, ordinary_visible)
                            } else {
                                None
                            };
                        #[cfg(target_os = "linux")]
                        let linked_download = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_download(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_download = false;
                        #[cfg(target_os = "linux")]
                        let linked_location = eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.whatsapp_compose_route(chat).is_some()
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && !timeline::durable_message_menu_open(ctx, chat, selection)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            );
                        #[cfg(not(target_os = "linux"))]
                        let linked_location = false;
                        #[cfg(target_os = "linux")]
                        let linked_preview = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.whatsapp_compose_route(chat).is_some()
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            );
                        #[cfg(not(target_os = "linux"))]
                        let linked_preview = false;
                        #[cfg(target_os = "linux")]
                        let linked_group_sender = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_begin_group_sender(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_group_sender = false;
                        #[cfg(target_os = "linux")]
                        let linked_quote_jump = eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.whatsapp_compose_route(chat).is_some()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            );
                        #[cfg(not(target_os = "linux"))]
                        let linked_quote_jump = false;
                        #[cfg(target_os = "linux")]
                        let linked_reply = linked_menu_eligible
                            && !durable.linked_date_open(chat)
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_begin_quoted_send(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_reply = false;
                        #[cfg(target_os = "linux")]
                        let linked_star = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_change_linked_star(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_star = false;
                        #[cfg(target_os = "linux")]
                        let linked_react = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_send_linked_reaction(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_react = false;
                        #[cfg(target_os = "linux")]
                        let linked_reaction_details = linked_react
                            && self
                                .whatsapp_link
                                .can_review_linked_reactions(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_reaction_details = false;
                        #[cfg(target_os = "linux")]
                        let linked_read_receipt = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_share_read_receipt(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_read_receipt = false;
                        #[cfg(target_os = "linux")]
                        let linked_delete_for_me = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_delete_for_me(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_delete_for_me = false;
                        #[cfg(target_os = "linux")]
                        let linked_poll_vote = eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && !timeline::durable_message_menu_open(ctx, chat, selection)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_review_poll_vote(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_poll_vote = false;
                        #[cfg(target_os = "linux")]
                        let linked_own = linked_menu_eligible
                            && crate::inbox::ordinary_linked_route(ctx, durable, chat)
                            && durable.context_chat(chat).is_none()
                            && !durable.history_pending(chat)
                            && matches!(
                                plan,
                                crate::durable_text::reading_position::ViewPlan::None
                            )
                            && self.whatsapp_link.can_change_linked_own(durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_own = false;
                        #[cfg(target_os = "linux")]
                        let linked_own_forward =
                            linked_own && self.whatsapp_link.can_forward_own(ctx, durable, chat);
                        #[cfg(not(target_os = "linux"))]
                        let linked_own_forward = false;
                        #[cfg(target_os = "linux")]
                        let linked_own_copy =
                            linked_own && self.whatsapp_link.can_copy_own(durable, chat);
                        #[cfg(target_os = "linux")]
                        let watch_copy_row = self.whatsapp_link.own_copy_target();
                        #[cfg(not(target_os = "linux"))]
                        let (linked_own_copy, watch_copy_row) = (false, None);
                        let (reaction_rows, reactions_allowed) =
                            durable.prepare_local_reaction_rows(ctx, &self.model, ordinary_visible);
                        let timeline::TimelineOutput {
                            reading,
                            intent,
                            visible_copy_row,
                            reaction_rows,
                        } = timeline::show_reading(
                            &mut viewport,
                            &mut self.model,
                            durable,
                            plan,
                            timeline::TimelineOptions {
                                observe: capture,
                                linked_keyboard,
                                queued_text_actions: may_change_queue,
                                reactions_allowed: !live_dialog && reactions_allowed,
                                reaction_rows,
                                workspace_pin_visit,
                                message_info_visit: message_info_visit.filter(|_| {
                                    matches!(
                                        plan,
                                        crate::durable_text::reading_position::ViewPlan::None
                                    )
                                }),
                                forward_batch_visit: forward_batch_visit.filter(|_| {
                                    matches!(
                                        plan,
                                        crate::durable_text::reading_position::ViewPlan::None
                                    )
                                }),
                                linked_download,
                                linked_location,
                                linked_preview,
                                linked_quote_jump,
                                linked_group_sender,
                                linked_reply,
                                linked_star,
                                linked_react,
                                linked_reaction_details,
                                linked_read_receipt,
                                linked_delete_for_me,
                                linked_poll_vote,
                                linked_own,
                                linked_own_forward,
                                linked_own_copy,
                                watch_copy_row,
                            },
                        );
                        durable.project_local_reactions(
                            ctx,
                            &self.model,
                            ordinary_visible,
                            reaction_rows.as_ref(),
                        );
                        #[cfg(target_os = "linux")]
                        self.whatsapp_link.finish_own_copy(
                            ctx,
                            durable,
                            &self.model,
                            visible_copy_row.filter(|_| intent.is_none()),
                        );
                        #[cfg(not(target_os = "linux"))]
                        let _ = visible_copy_row;

                        match intent {
                            None => durable.record_reading(chat, reading),
                            Some(timeline::DurableMessageIntent::Star(star)) if !live_dialog => {
                                if matches!(
                                    star,
                                    crate::durable_text::message_stars::StarIntent::OpenSaved
                                ) {
                                    ctx.memory_mut(|memory| memory.close_popup());
                                }
                                durable.update_message_stars(ctx, chat, selection, Some(star));
                            }
                            Some(timeline::DurableMessageIntent::Forward(id)) if !live_dialog => {
                                durable.begin_forward_text(ctx, &self.model, id);
                            }
                            Some(timeline::DurableMessageIntent::QueuedEdit(id))
                                if may_change_queue =>
                            {
                                // Re-read live modal/route state at dispatch; an old
                                // menu item isn't permission under a new owner.
                                durable.begin_queued_text_edit(
                                    ctx,
                                    &self.model,
                                    !self.starred_sidebar,
                                    id,
                                );
                            }
                            Some(timeline::DurableMessageIntent::QueuedCancel(id))
                                if may_change_queue =>
                            {
                                durable.begin_queued_text_cancel(
                                    ctx,
                                    &self.model,
                                    !self.starred_sidebar,
                                    id,
                                );
                            }
                            Some(timeline::DurableMessageIntent::LocalReaction(id))
                                if !live_dialog =>
                            {
                                durable.begin_local_reaction(
                                    ctx,
                                    &self.model,
                                    ordinary_visible,
                                    id,
                                );
                            }
                            Some(timeline::DurableMessageIntent::WorkspacePin(target))
                                if !live_dialog =>
                            {
                                durable.begin_workspace_pin_from_timeline(
                                    ctx,
                                    &self.model,
                                    ordinary_visible,
                                    target,
                                );
                            }
                            Some(timeline::DurableMessageIntent::MessageInfo(target))
                                if !live_dialog =>
                            {
                                durable.begin_message_info(
                                    ctx,
                                    &self.model,
                                    ordinary_visible,
                                    target,
                                );
                            }
                            Some(timeline::DurableMessageIntent::ForwardBatch(target))
                                if !live_dialog =>
                            {
                                durable.begin_forward_batch(
                                    ctx,
                                    &self.model,
                                    ordinary_visible,
                                    target,
                                );
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedGroupSender(id))
                                if linked_group_sender =>
                            {
                                if self.whatsapp_link.can_begin_group_sender(durable, chat)
                                    && let Some(epoch) =
                                        self.whatsapp_link.group_sender_epoch(durable, chat)
                                {
                                    durable.begin_linked_group_sender(ctx, &self.model, id, epoch);
                                }
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedQuoteJump(
                                source,
                                target,
                            )) if linked_quote_jump => {
                                durable.begin_linked_quote_jump(ctx, &self.model, source, target);
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedReply(id))
                                if linked_reply =>
                            {
                                self.whatsapp_link
                                    .begin_quoted_send(ctx, durable, &self.model, id);
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedGroupReceipts(id))
                                if linked_own =>
                            {
                                self.whatsapp_link.begin_group_receipts(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedOwnCopy(id))
                                if linked_own_copy =>
                            {
                                self.whatsapp_link
                                    .begin_own_copy(ctx, durable, &self.model, id);
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedOwnForward(id))
                                if linked_own_forward =>
                            {
                                self.whatsapp_link
                                    .begin_forward_own(ctx, durable, &self.model, id);
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedOwn(id, delete))
                                if linked_own =>
                            {
                                self.whatsapp_link.begin_linked_own(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                    delete,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedPollVote(id))
                                if linked_poll_vote =>
                            {
                                self.whatsapp_link
                                    .begin_poll_vote(ctx, durable, &self.model, id);
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedDeleteForMe(id))
                                if linked_delete_for_me =>
                            {
                                self.whatsapp_link.begin_delete_for_me(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedReadReceipt(id))
                                if linked_read_receipt =>
                            {
                                self.whatsapp_link.begin_read_receipt(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedReactionDetails(id))
                                if linked_reaction_details =>
                            {
                                self.whatsapp_link.begin_linked_reaction_details(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedReact(id))
                                if linked_react =>
                            {
                                self.whatsapp_link.begin_linked_reaction(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedPin(id)) if linked_react => {
                                self.whatsapp_link.begin_linked_message_pin(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedStar(id)) if linked_star => {
                                self.whatsapp_link.begin_linked_star_action(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedPreview(id))
                                if linked_preview =>
                            {
                                self.whatsapp_link.begin_saved_link_preview(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedLocation(id))
                                if linked_location =>
                            {
                                self.whatsapp_link.begin_saved_location(
                                    ctx,
                                    durable,
                                    &self.model,
                                    id,
                                );
                                return;
                            }
                            #[cfg(target_os = "linux")]
                            Some(timeline::DurableMessageIntent::LinkedDownload(id))
                                if linked_download =>
                            {
                                self.whatsapp_link
                                    .begin_download(ctx, durable, &self.model, id);
                            }
                            _ => {}
                        }
                    } else {
                        timeline::show(&mut viewport, &mut self.model, None);
                    }
                    let mut composer = child(ui, "composer", input);
                    if let Some(durable) = &mut self.durable {
                        let locked = media_dialog
                            || group_dialog
                            || new_dialog
                            || durable.group_dialog_open()
                            || durable.image_dialog_open()
                            || durable.message_stars_open()
                            || durable.forward_dialog_open()
                            || durable.scoped_editor_open()
                            || timeline::durable_message_menu_open(
                                ctx,
                                self.model.active,
                                selection_generation(ctx),
                            )
                            || palette_owns_input
                            || durable.locked(self.model.active);
                        if durable.is_whatsapp_chat(self.model.active) {
                            #[cfg(target_os = "linux")]
                            {
                                let chat = self.model.active;
                                let ordinary = !locked
                                    && !input_owned
                                    && !self.starred_sidebar
                                    && self.model.query.trim().is_empty()
                                    && !timeline::find_open(ctx, chat)
                                    && !ctx.input(|input| input.viewport().close_requested());
                                let mut dock = child(
                                    &mut composer,
                                    "linked-conversation-actions",
                                    input.shrink2(vec2(14.0, 6.0)),
                                );
                                match self.linked_dock.show(
                                    &mut dock,
                                    &self.model,
                                    durable,
                                    &mut self.whatsapp_link,
                                    ordinary,
                                ) {
                                    linked_composer::Action::None => {}
                                    linked_composer::Action::Write => {
                                        self.whatsapp_link.begin_send(ctx, durable, &self.model)
                                    }
                                    linked_composer::Action::ShareStaticLocation => self
                                        .whatsapp_link
                                        .begin_share_static_location(ctx, durable, &self.model),
                                    linked_composer::Action::ShareContactCard => self
                                        .whatsapp_link
                                        .begin_share_contact(ctx, durable, &self.model),
                                    linked_composer::Action::CreateGroupPoll => self
                                        .whatsapp_link
                                        .begin_group_poll(ctx, durable, &self.model),
                                    linked_composer::Action::Connection => {
                                        self.whatsapp_link.open(ctx)
                                    }
                                    linked_composer::Action::ContactAbout => self
                                        .whatsapp_link
                                        .begin_contact_about(ctx, durable, &self.model),
                                    linked_composer::Action::RecentCalls => self
                                        .whatsapp_link
                                        .begin_recent_calls(ctx, durable, &self.model),
                                    linked_composer::Action::SharedWallpaper(choice) => self
                                        .whatsapp_link
                                        .apply_shared_wallpaper(ctx, &self.model, durable, choice),
                                    linked_composer::Action::SavedUnread => self
                                        .whatsapp_link
                                        .begin_saved_unread(ctx, durable, &self.model),
                                    linked_composer::Action::ContactCard => self
                                        .whatsapp_link
                                        .begin_contact_card(ctx, durable, &self.model),
                                    linked_composer::Action::SharedMedia => self
                                        .whatsapp_link
                                        .begin_shared_media(ctx, durable, &self.model),
                                    linked_composer::Action::GroupInfo => self
                                        .whatsapp_link
                                        .begin_group_info(ctx, durable, &self.model),
                                    linked_composer::Action::Stars => self
                                        .whatsapp_link
                                        .open_linked_stars(ctx, durable, &self.model),
                                }
                            }
                        } else {
                            let offline = !durable.can_queue(self.model.active);
                            if composer::durable(&mut composer, &mut self.model, locked, offline) {
                                durable.submit(&self.model);
                                ctx.request_repaint();
                            }
                        }
                    } else {
                        composer::show(&mut composer, &mut self.model);
                    }
                } else if let Some(durable) = &mut self.durable {
                    durable.pause_reading_visit();
                    durable.leave_message_stars_view();
                }
                if toggle_theme {
                    self.model.dark = !self.model.dark;
                    ctx.request_repaint();
                }
                if let Some(durable) = &mut self.durable {
                    durable.group_dialog(ui, &mut self.model);
                }
                if let Some(id) = ui.data_mut(|d| d.remove_temp::<u64>(Id::new("open-chat")))
                    && self.model.active_id() == Some(id)
                {
                    self.conversation = true;
                    if self
                        .durable
                        .as_ref()
                        .is_some_and(|store| store.is_whatsapp_chat(id))
                    {
                        #[cfg(target_os = "linux")]
                        self.linked_dock.focus_chat(ctx, id);
                    } else {
                        #[cfg(target_os = "linux")]
                        self.linked_dock.clear_focus();
                        if !self
                            .durable
                            .as_ref()
                            .is_some_and(|store| store.scoped_editor_open())
                        {
                            composer::focus(ui, id);
                        }
                    }
                }
                if !desktop_mode && let (Some(left), Some(right)) = (list, chat) {
                    ui.painter().rect_filled(
                        Rect::from_min_max(left.right_top(), right.left_bottom()),
                        0,
                        p.stroke,
                    );
                }
                ui.painter().hline(
                    if desktop_mode {
                        screen.left() + desktop::RAIL..=screen.right()
                    } else {
                        screen.left()..=screen.right()
                    },
                    screen.top() + HEADER - 0.5,
                    Stroke::new(1.0_f32, p.stroke),
                );
            });
        // Normal post-paint controllers cannot acquire a second foreground
        // owner after the chat menu just opened the inert PDF tray.
        if self
            .durable
            .as_ref()
            .is_some_and(|durable| durable.pdf_tray_open())
        {
            return;
        }
        if let Some(durable) = &mut self.durable {
            durable.media_dialog(ctx, p);
            if !(durable.image_dialog_open()
                || durable.group_dialog_open()
                || durable.new_chat_dialog_open()
                || durable.forward_dialog_open()
                || durable.scoped_editor_open()
                || timeline::dialog_open(ctx)
                || command_palette::is_open(ctx))
                && let Some(chat) = self.model.active_id()
            {
                durable.show_saved_stars(ctx, chat);
            }
            let conversation_visible = self.model.active_id().is_some()
                && (self.conversation || ctx.screen_rect().width() >= SPLIT_AT);
            durable.show_forward_text(ctx, &self.model, conversation_visible);
            durable.finish_queued_text_edit(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.finish_queued_text_cancel(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.finish_local_chat_rename(
                ctx,
                &mut self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.show_local_reaction(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.show_workspace_pin_set(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.finish_message_info_focus(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            durable.finish_pdf_tray_focus(
                ctx,
                &self.model,
                conversation_visible && !self.starred_sidebar,
            );
            if !(durable.image_dialog_open()
                || durable.group_dialog_open()
                || durable.message_stars_open()
                || durable.forward_dialog_open()
                || durable.scoped_editor_open()
                || timeline::dialog_open(ctx))
            {
                durable.finish_new_chat_focus(ctx);
            }
            if ctx.input(|input| !input.events.is_empty()) {
                ctx.request_repaint();
            }
        }
        if !self
            .durable
            .as_ref()
            .is_some_and(|store| store.scoped_editor_open())
        {
            command_palette::finish_focus(ctx);
        }
        self.save_local(ctx);
    }
}

fn starred_open_interrupted(ctx: &Context, sidebar: Rect, active: Option<u64>) -> bool {
    // Don't finish a deferred row open over a new composer/Find edit or a
    // pointer action in the workspace about to open its own menu.
    let editor_owns_input = active.is_some_and(|chat| {
        composer::owns_keyboard(ctx, chat) || timeline::find_owns_keyboard(ctx, chat)
    });
    ctx.input(|input| {
        input.viewport().close_requested()
            || input.events.iter().any(|event| match event {
                egui::Event::PointerButton { pos, .. } => !sidebar.contains(*pos),
                egui::Event::Text(_) | egui::Event::Paste(_) | egui::Event::Ime(_) => true,
                egui::Event::Cut | egui::Event::Copy => editor_owns_input,
                egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => {
                    editor_owns_input
                        || (*key == Key::F && modifiers.matches_exact(Modifiers::COMMAND))
                }
                _ => false,
            })
    })
}

enum EmptyAction {
    None,
    NewChat,
    Groups,
}

fn workspace_empty(
    ui: &mut Ui,
    rect: Rect,
    p: Palette,
    empty: bool,
    interactive: bool,
) -> EmptyAction {
    ui.painter().rect_filled(rect, 0, p.canvas);
    let content = Rect::from_center_size(
        rect.center(),
        vec2((rect.width() - 40.0).clamp(0.0, 420.0), 144.0),
    );
    let mut pane = child(ui, "workspace-empty", content);
    let mut action = EmptyAction::None;
    pane.vertical_centered(|ui| {
        let headline = if empty {
            "No chats yet"
        } else {
            "Choose a chat"
        };
        ui.label(
            egui::RichText::new(headline)
                .size(22.0)
                .strong()
                .color(p.ink),
        );
        ui.add_space(8.0);
        let hint = if empty {
            "Create a local chat or group to get started. Nothing is linked or delivered."
        } else {
            "Select a saved chat from the sidebar to open its local history."
        };
        ui.label(egui::RichText::new(hint).size(14.0).color(p.muted));
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.add_space((ui.available_width() - 184.0).max(0.0) / 2.0);
            if ui
                .add_enabled(interactive, desktop::history_button("New chat", p))
                .clicked()
            {
                action = EmptyAction::NewChat;
            }
            if ui
                .add_enabled(interactive, desktop::history_button("Local groups", p))
                .clicked()
            {
                action = EmptyAction::Groups;
            }
        });
    });
    action
}

fn panes(screen: Rect, conversation: bool) -> (Option<Rect>, Option<Rect>) {
    if screen.width() < SPLIT_AT {
        return (
            (!conversation).then_some(screen),
            conversation.then_some(screen),
        );
    }
    let width = (screen.width() * 0.304).round().clamp(308.0, 382.0);
    let (left, mut right) = screen.split_left_right_at_x(screen.left() + width);
    right.min.x += 1.0;
    (Some(left), Some(right))
}

fn child(ui: &mut Ui, name: &str, rect: Rect) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().id_salt(name).max_rect(rect));
    child.set_clip_rect(ui.clip_rect().intersect(rect));
    child
}

fn icon_button(ui: &Ui, rect: Rect, label: &'static str, p: Palette) -> bool {
    let response = ui.interact(rect, ui.make_persistent_id(label), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if response.hovered() || response.has_focus() {
        ui.painter().circle_filled(rect.center(), 18.0, p.hover);
    }
    response.on_hover_text(label).clicked()
}

fn brand_header(ui: &mut Ui, dark: bool, p: Palette, label: &str, preview_toggle: bool) -> bool {
    let rect = ui.max_rect();
    let center = rect.center();
    let painter = ui.painter();
    brand::wordmark(painter, pos2(rect.left() + 22.0, center.y), p);
    painter.text(
        pos2(rect.left() + 135.0, center.y + 1.0),
        egui::Align2::LEFT_CENTER,
        label,
        FontId::proportional(13.0),
        p.muted,
    );
    if !preview_toggle {
        return false;
    }
    let origin = pos2(rect.right() - 34.0, center.y);
    let clicked = icon_button(
        ui,
        Rect::from_center_size(origin, vec2(40.0, 40.0)),
        if dark {
            "Use light theme"
        } else {
            "Use dark theme"
        },
        p,
    );
    let stroke = Stroke::new(1.65_f32, p.ink);
    if dark {
        painter.circle_stroke(origin, 4.4, stroke);
        for i in 0..8 {
            let v = egui::Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
            painter.line_segment([origin + v * 7.0, origin + v * 10.0], stroke);
        }
    } else {
        let edge = |angle: f32| origin + egui::Vec2::angled(angle) * 8.0;
        let start = -1.64;
        let end = -6.21;
        let mut arc = egui::epaint::CubicBezierShape::from_points_stroke(
            [
                edge(start),
                origin + vec2(-3.0, -2.0),
                origin + vec2(2.0, 3.0),
                edge(end),
            ],
            false,
            Color32::TRANSPARENT,
            stroke,
        )
        .flatten(Some(0.1));
        arc.extend((1..24).map(|n| edge(egui::lerp(end..=start, n as f32 / 24.0))));
        painter.add(egui::Shape::closed_line(arc, stroke));
    }
    clicked
}

fn back_button(ui: &Ui, rect: Rect, p: Palette) -> bool {
    let center = rect.left_center() + vec2(30.0, 0.0);
    let clicked = icon_button(
        ui,
        Rect::from_center_size(center, vec2(40.0, 40.0)),
        "Back to chats (Alt+Left)",
        p,
    );
    let stroke = Stroke::new(1.8_f32, p.ink);
    let left = center - vec2(8.0, 0.0);
    ui.painter()
        .line_segment([left, center + vec2(8.0, 0.0)], stroke);
    ui.painter().add(egui::Shape::line(
        vec![center + vec2(-1.0, -7.0), left, center + vec2(-1.0, 7.0)],
        stroke,
    ));
    clicked
}

#[cfg(test)]
mod tests;

#[cfg(all(test, target_os = "linux"))]
mod starred_sidebar_tests;

#[cfg(test)]
mod workspace_acceptance;
