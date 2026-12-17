//! Local inbox. Rows refer to model data, but focus and activation always use stable IDs.
use crate::activity_time::{self, FrameClock};
use crate::durable_text::{DurableText, Hit, unread::Badge};
use crate::model::{Chat, Model};
use crate::shell;
use eframe::egui::{
    self, Align2, Color32, FontId, Key, Modifiers, Pos2, Rect, Sense, Stroke, StrokeKind,
    WidgetInfo, WidgetType, pos2, vec2,
};
use std::collections::{BTreeMap, BTreeSet};
#[cfg(target_os = "linux")]
use wasabi_backend::whatsapp_text::compose_drafts::Route as SavedRoute;

const INSET: f32 = 20.0;
const ROW_HEIGHT: f32 = 72.0;

#[derive(Clone, Copy, Default, PartialEq, Hash)]
enum Filter {
    #[default]
    All,
    Unread,
    Groups,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum LinkedKind {
    All,
    Unread,
    Favourites,
    Drafts,
    Direct,
    Groups,
}

impl LinkedKind {
    fn contains(self, durable: &DurableText, chat: u64) -> bool {
        durable.is_whatsapp_chat(chat)
            && match self {
                Self::All | Self::Unread | Self::Favourites | Self::Drafts => true,
                Self::Direct => !durable.is_whatsapp_group(chat),
                Self::Groups => durable.is_whatsapp_group(chat),
            }
    }

    fn includes_list_row(self, durable: &DurableText, chat: u64) -> bool {
        self.contains(durable, chat)
            && match self {
                Self::Unread => durable.unread_badge(chat).is_some_and(Badge::visible),
                Self::Favourites => durable.is_linked_favourite(chat),
                #[cfg(target_os = "linux")]
                Self::Drafts => durable.has_saved_whatsapp_draft(chat),
                #[cfg(not(target_os = "linux"))]
                Self::Drafts => false,
                _ => true,
            }
    }

    fn search_visibility(self) -> wasabi_backend::SearchVisibility {
        match self {
            Self::All | Self::Drafts => wasabi_backend::SearchVisibility::WhatsApp,
            Self::Unread => wasabi_backend::SearchVisibility::WhatsAppUnread,
            Self::Favourites => wasabi_backend::SearchVisibility::WhatsAppFavourites,
            Self::Direct => wasabi_backend::SearchVisibility::WhatsAppDirect,
            Self::Groups => wasabi_backend::SearchVisibility::WhatsAppGroups,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Target {
    chat: u64,
    message: Option<u64>,
}

#[derive(Clone, Default)]
struct Inbox {
    filter: Filter,
    cursor: Option<Target>,
    archived: bool,
    favourites: bool,
    linked: Option<LinkedKind>,
    other_query: String,
    rendered: Option<RenderedList>,
    #[cfg(target_os = "linux")]
    favourite_menu: Option<FavouriteMenu>,
    #[cfg(target_os = "linux")]
    last_visit: Option<SavedChatVisit>,
}

#[derive(Clone, Copy)]
struct RenderedList {
    route: egui::Id,
    area: egui::Id,
    #[cfg(target_os = "linux")]
    clip: Rect,
}

#[cfg(target_os = "linux")]
impl RenderedList {
    fn chat_outside_clip(self, chat: u64, rows: &[Row], chats: &[Chat]) -> bool {
        if self.clip.height() <= 0.0 || self.clip.width() <= 0.0 {
            return false;
        }
        let mut top = 0.0;
        for row in rows {
            let bottom = top + row.height();
            if let Row::Chat(index) = *row
                && chats[index].id == chat
            {
                return bottom <= self.clip.top() || top >= self.clip.bottom();
            }
            top = bottom;
        }
        false
    }
}

/// Two deliberate visits in one list. Restoring an active chat or opening
/// one from another surface doesn't seed this session-only history.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct SavedChatVisit {
    list: egui::Id,
    selection: u64,
    current: SavedRoute,
    previous: Option<SavedRoute>,
}

#[cfg(target_os = "linux")]
fn still_listed(route: SavedRoute, store: &DurableText, visible: &BTreeSet<u64>) -> Option<u64> {
    let chat = u64::try_from(route.conversation).ok()?;
    (visible.contains(&chat)
        && store.archive_contains(chat, false)
        && store.whatsapp_saved_route(chat) == Some(route))
    .then_some(chat)
}

#[cfg(target_os = "linux")]
type FavouriteChoice = (SavedRoute, i64, bool);

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
struct FavouriteMenu {
    popup: egui::Id,
    selection: u64,
    choice: FavouriteChoice,
}

#[cfg(target_os = "linux")]
fn close_favourite_menu(ctx: &egui::Context, state: &mut Option<FavouriteMenu>) {
    if let Some(menu) = state.take() {
        ctx.memory_mut(|memory| {
            if memory.is_popup_open(menu.popup) {
                memory.close_popup();
            }
        });
    }
}

#[cfg(target_os = "linux")]
fn favourite_shortcut(ui: &egui::Ui, row: &egui::Response) -> bool {
    row.has_focus()
        && !row.gained_focus()
        && ui.input_mut(|input| {
            let mut fresh = false;
            input.events.retain(|event| {
                if let egui::Event::Key {
                    key: Key::F10,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } = event
                    && *modifiers == Modifiers::SHIFT
                {
                    fresh |= !*repeat;
                    false
                } else {
                    true
                }
            });
            fresh
        })
}

#[cfg(target_os = "linux")]
fn favourite_menu(
    ui: &egui::Ui,
    row: &egui::Response,
    popup: egui::Id,
    choice: FavouriteChoice,
    state: &mut Option<FavouriteMenu>,
) -> Option<FavouriteChoice> {
    let ctx = ui.ctx();
    let selection = shell::selection_generation(ctx);
    if state.is_some_and(|menu| {
        menu.popup != popup
            || menu.selection != selection
            || menu.choice != choice
            || !ctx.memory(|memory| memory.is_popup_open(menu.popup))
    }) {
        close_favourite_menu(ctx, state);
    }
    let may_open = !ctx.memory(|memory| memory.any_popup_open());
    let keyboard = may_open && favourite_shortcut(ui, row);
    let opening = may_open && (row.secondary_clicked() || keyboard);
    if opening {
        *state = Some(FavouriteMenu {
            popup,
            selection,
            choice,
        });
        ctx.memory_mut(|memory| memory.open_popup(popup));
        ctx.request_repaint();
    }
    if state.is_none() {
        return None;
    }
    let direction = if row.rect.center().y < ui.clip_rect().center().y {
        egui::AboveOrBelow::Below
    } else {
        egui::AboveOrBelow::Above
    };
    let clicked = egui::popup_above_or_below_widget(
        ui,
        popup,
        row,
        direction,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| {
            let action = ui.button(if choice.2 {
                "Remove from local Favourites"
            } else {
                "Add to local Favourites"
            });
            if opening && keyboard {
                action.request_focus();
            }
            ui.weak("Only this Workspace changes.");
            !opening && crate::whatsapp_link::fresh_link_activation(ctx, &action)
        },
    )
    .unwrap_or_default();
    if clicked {
        close_favourite_menu(ctx, state);
        ctx.request_repaint();
        Some(choice)
    } else {
        None
    }
}

/// Only the unsearched list has fixed-height chat rows. Keep a stable chat ID,
/// not a rank: recency and pinning can change while another tray is open.
#[derive(Clone, Copy)]
struct ListAnchor {
    chat: u64,
    clipped: f32,
}

impl ListAnchor {
    fn capture(rows: &[Row], chats: &[Chat], offset: f32) -> Option<Self> {
        // At the top, always show the newest list head on return.
        if !offset.is_finite() || offset <= 0.0 {
            return None;
        }
        let Row::Chat(index) = *rows.get((offset / ROW_HEIGHT).floor() as usize)? else {
            return None;
        };
        Some(Self {
            chat: chats.get(index)?.id,
            clipped: offset % ROW_HEIGHT,
        })
    }

    fn resolve(self, rows: &[Row], chats: &[Chat], height: f32) -> Option<f32> {
        let rank = rows
            .iter()
            .position(|row| matches!(*row, Row::Chat(index) if chats[index].id == self.chat))?;
        let last = (rows.len() as f32 * ROW_HEIGHT - height).max(0.0);
        Some((rank as f32 * ROW_HEIGHT + self.clipped).min(last))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Row {
    Heading(&'static str, usize),
    Chat(usize),
    Message(usize, usize),
    Durable(usize, Target),
}

impl Row {
    fn target(self, chats: &[Chat]) -> Option<Target> {
        match self {
            Self::Heading(..) => None,
            Self::Durable(_, target) => Some(target),
            Self::Chat(c) => Some(Target {
                chat: chats[c].id,
                message: None,
            }),
            Self::Message(c, m) => Some(Target {
                chat: chats[c].id,
                message: Some(chats[c].messages[m].id),
            }),
        }
    }

    fn height(self) -> f32 {
        if matches!(self, Self::Heading(..)) {
            32.0
        } else {
            ROW_HEIGHT
        }
    }
}

fn passes_filter(chat: &Chat, filter: Filter) -> bool {
    (filter != Filter::Unread || chat.unread != 0) && (filter != Filter::Groups || chat.group)
}

fn visible(chats: &[Chat], filter: Filter, needle: &str) -> Vec<Row> {
    project_rows(chats, filter, needle, None, None)
}

fn project_rows(
    chats: &[Chat],
    filter: Filter,
    needle: &str,
    durable: Option<&[Hit]>,
    visible: Option<&BTreeSet<u64>>,
) -> Vec<Row> {
    let mut direct = Vec::new();
    let mut groups = Vec::new();
    let mut messages = Vec::new();
    // Keep the model's recency order inside each pin partition. No history scan at rest.
    for pinned in [true, false] {
        for (c, chat) in chats.iter().enumerate() {
            let included = visible.map_or_else(
                || passes_filter(chat, filter),
                |visible| visible.contains(&chat.id),
            );
            if chat.pinned != pinned || !included {
                continue;
            }
            if needle.is_empty() {
                direct.push(Row::Chat(c));
                continue;
            }
            if chat.name.to_lowercase().contains(needle) {
                let section = if chat.group { &mut groups } else { &mut direct };
                section.push(Row::Chat(c));
            }
            if durable.is_none() {
                for (m, message) in chat.messages.iter().enumerate().rev() {
                    if message.text.to_lowercase().contains(needle) {
                        messages.push(Row::Message(c, m));
                    }
                }
            }
        }
    }
    if needle.is_empty() {
        return direct;
    }
    if let Some(hits) = durable {
        messages.extend(
            hits.iter()
                .enumerate()
                .filter(|(_, hit)| visible.is_none_or(|visible| visible.contains(&hit.chat)))
                .map(|(index, hit)| {
                    Row::Durable(
                        index,
                        Target {
                            chat: hit.chat,
                            message: Some(hit.message.id),
                        },
                    )
                }),
        );
    }
    let mut rows = Vec::new();
    for (label, results) in [
        ("Chats", direct),
        ("Groups", groups),
        ("Messages", messages),
    ] {
        if !results.is_empty() {
            rows.push(Row::Heading(label, results.len()));
            rows.extend(results);
        }
    }
    rows
}

fn step(
    rows: &[Row],
    chats: &[Chat],
    from: Option<Target>,
    backwards: bool,
    chats_only: bool,
) -> Option<Target> {
    let targets = rows
        .iter()
        .filter_map(|r| r.target(chats))
        .filter(|t| !chats_only || t.message.is_none());
    let mut first = None;
    let mut previous = None;
    let mut take_next = false;
    for target in targets {
        first.get_or_insert(target);
        if take_next {
            return Some(target);
        }
        if Some(target) == from {
            if backwards {
                if previous.is_some() {
                    return previous;
                }
            } else {
                take_next = true;
            }
        }
        previous = Some(target);
    }
    if backwards { previous } else { first }
}

/// Match offsets in folded text do not address the source (e.g. dotted capital I).
fn match_range(text: &str, needle: &str) -> Option<std::ops::Range<usize>> {
    if needle.is_empty() {
        return None;
    }
    let start = text.to_lowercase().find(needle)?;
    let mut left = None;
    let mut folded = 0;
    for (i, c) in text.char_indices() {
        folded += c.to_lowercase().map(char::len_utf8).sum::<usize>();
        if folded > start {
            left.get_or_insert(i);
        }
        if folded >= start + needle.len() {
            return Some(left?..i + c.len_utf8());
        }
    }
    None
}

fn excerpt(text: &str, needle: &str) -> String {
    let skip = match_range(text, needle).map_or(0, |hit| {
        let before = &text[..hit.start];
        let Some((start, _)) = before.char_indices().rev().nth(11) else {
            return 0;
        };
        // Start on a word boundary where possible, otherwise show a little context.
        before[start..]
            .find(char::is_whitespace)
            .map_or(start, |off| {
                before.len() - before[start + off..].trim_start().len()
            })
    });
    let mut result = String::new();
    if skip != 0 {
        result.push('…');
    }
    result.extend(
        text[skip..]
            .chars()
            .take(140)
            .map(|c| if c.is_control() { ' ' } else { c }),
    );
    result
}

pub fn show(ui: &mut egui::Ui, model: &mut Model) {
    render(ui, model, None, true);
}

pub(crate) fn show_durable(
    ui: &mut egui::Ui,
    model: &mut Model,
    durable: &mut DurableText,
    interactive: bool,
) {
    render(ui, model, Some(durable), interactive);
}

fn inbox_input_id(ctx: &egui::Context, action: &'static str) -> egui::Id {
    egui::Id::new(("inbox-profile-input", shell::view_session_id(ctx), action))
}

/// The actual session-scoped Inbox route, not a guess from active chat
/// membership. Compact conversation mode retains the last rendered route.
pub(crate) fn ordinary_all_route(ctx: &egui::Context) -> bool {
    let route = inbox_input_id(ctx, "ordinary-all-route");
    ctx.data(|data| data.get_temp::<bool>(route))
        .unwrap_or_default()
}

fn linked_kind(ctx: &egui::Context) -> Option<LinkedKind> {
    let key = inbox_input_id(ctx, "linked-kind");
    ctx.data(|data| data.get_temp(key))
}

pub(crate) fn linked_only_route(ctx: &egui::Context) -> bool {
    linked_kind(ctx).is_some()
}

/// Keep conversation keyboard focus bound to the exact current Inbox filter.
pub(crate) fn linked_focus_route(ctx: &egui::Context) -> egui::Id {
    egui::Id::new((
        ordinary_all_route(ctx),
        linked_kind(ctx).map(|kind| std::mem::discriminant(&kind)),
    ))
}

/// Active-chat actions stay on the exact linked route even if that chat
/// leaves a filtered list after an explicit local read or preference change.
pub(crate) fn inbox_scope_allows(ctx: &egui::Context, durable: &DurableText, chat: u64) -> bool {
    linked_kind(ctx)
        .is_none_or(|kind| kind.contains(durable, chat) && durable.archive_contains(chat, false))
}

/// New destinations offered by Inbox navigation or the command palette
/// also have to be members of the currently displayed list.
pub(crate) fn inbox_discovery_allows(
    ctx: &egui::Context,
    durable: &DurableText,
    chat: u64,
) -> bool {
    linked_kind(ctx).is_none_or(|kind| {
        durable.archive_contains(chat, false) && kind.includes_list_row(durable, chat)
    })
}

/// The WhatsApp tray permits its own linked actions, never the local
/// All-route controls of an old selection left outside this tray.
pub(crate) fn ordinary_linked_route(ctx: &egui::Context, durable: &DurableText, chat: u64) -> bool {
    durable.is_whatsapp_chat(chat)
        && (ordinary_all_route(ctx)
            || (linked_only_route(ctx) && inbox_scope_allows(ctx, durable, chat)))
}

pub(crate) fn focus_search(ctx: &egui::Context) {
    let target = inbox_input_id(ctx, "focus");
    ctx.data_mut(|data| data.insert_temp(target, true));
    ctx.request_repaint();
}

pub(crate) fn focus_all_search(ctx: &egui::Context) {
    let target = inbox_input_id(ctx, "focus-all");
    ctx.data_mut(|data| data.insert_temp(target, true));
    focus_search(ctx);
}

pub(crate) fn reveal_local_chat(ctx: &egui::Context, chat: u64) {
    let target = inbox_input_id(ctx, "reveal");
    ctx.data_mut(|data| data.insert_temp(target, chat));
    ctx.request_repaint();
}

fn render(
    ui: &mut egui::Ui,
    model: &mut Model,
    mut durable: Option<&mut DurableText>,
    interactive: bool,
) {
    // Keep row and search widget IDs stable, but isolate tray and list state
    // when a window or Studio owner shares this egui context.
    let layout_id = ui.make_persistent_id("inbox");
    let state_id = layout_id.with((shell::view_session_id(ui.ctx()), ui.ctx().viewport_id()));
    let mut state = ui
        .data_mut(|d| d.get_temp::<Inbox>(state_id))
        .unwrap_or_default();
    let search = layout_id.with("query");
    let reveal_id = inbox_input_id(ui.ctx(), "reveal");
    let reveal = ui.data_mut(|data| data.remove_temp::<u64>(reveal_id));
    let all_id = inbox_input_id(ui.ctx(), "focus-all");
    let focus_all = interactive
        && ui
            .data_mut(|data| data.remove_temp::<bool>(all_id))
            .unwrap_or_default();
    let mut favourites_toggle = false;
    if reveal.is_some() || focus_all {
        state.filter = Filter::All;
        state.linked = if focus_all {
            None
        } else {
            reveal
                .filter(|&chat| {
                    durable
                        .as_deref()
                        .is_some_and(|store| store.is_whatsapp_chat(chat))
                })
                .map(|_| LinkedKind::All)
        };
        if state.favourites
            && let Some(store) = &mut durable
        {
            state.favourites = false;
            store.select_favourites_tray(false);
        }
        if state.archived
            && let Some(store) = &mut durable
        {
            state.archived = false;
            if reveal.is_some() {
                state.other_query = std::mem::take(&mut model.query);
            } else {
                std::mem::swap(&mut model.query, &mut state.other_query);
            }
            store.select_archive_tray(false);
        }
        if reveal.is_some() {
            model.query.clear();
        }
    }
    let focus_id = inbox_input_id(ui.ctx(), "focus");
    let focus_requested = ui
        .data_mut(|data| data.remove_temp::<bool>(focus_id))
        .unwrap_or_default();
    let focused_shortcut = interactive
        && (focus_requested || ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)));
    if focused_shortcut
        && state.favourites
        && let Some(store) = &mut durable
    {
        state.favourites = false;
        favourites_toggle = true;
        state.filter = Filter::All;
        store.select_favourites_tray(false);
    }
    if focus_requested {
        crate::command_palette::focus_after_layout(ui.ctx(), search);
    }
    if focused_shortcut {
        ui.memory_mut(|m| m.request_focus(search));
    }
    let focused = ui.memory(|m| m.has_focus(search));
    // egui may surrender edit focus before the widget sees Escape.
    let escape = interactive
        && (focused || ui.memory(|m| m.had_focus_last_frame(search)))
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape));
    let enter = interactive
        && focused
        && ui.input_mut(|i| {
            i.events.iter().any(|event| {
                matches!(event,
            egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                if *modifiers == Modifiers::NONE)
            }) && i.consume_key(Modifiers::NONE, Key::Enter)
        });
    let up =
        interactive && focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowUp));
    let down =
        interactive && focused && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::ArrowDown));
    let back = interactive
        && ui.input_mut(|i| i.consume_key(Modifiers::CTRL | Modifiers::SHIFT, Key::Tab));
    let next = interactive && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Tab));
    if escape {
        model.query.clear();
        ui.memory_mut(|m| m.surrender_focus(search));
    }

    ui.add_space(12.0);
    let edited = !state.favourites
        && ui
            .add_enabled_ui(interactive, |ui| {
                search_bar(ui, search, model, durable.is_some(), state.linked)
            })
            .inner;
    ui.add_space(8.0);
    let mut archive_toggle = false;
    let mut linked_toggle = false;
    if let Some(store) = &mut durable {
        let mut open_search = false;
        let mut toggle_favourites = false;
        ui.indent("inbox-trays", |ui| {
            ui.horizontal_wrapped(|ui| {
                let back = (state.archived || state.favourites || state.linked.is_some())
                    && interactive
                    && ui.input_mut(|input| input.consume_key(Modifiers::ALT, Key::ArrowLeft));
                let button = |ui: &mut egui::Ui, text| {
                    ui.add_enabled(interactive, egui::Button::new(text))
                        .clicked()
                };
                if state.favourites {
                    toggle_favourites = button(ui, "Back to chats") || back;
                    open_search = button(ui, "Search all chats");
                } else if state.archived {
                    archive_toggle = button(ui, "Back to chats") || back;
                } else if state.linked.is_some() {
                    linked_toggle = button(ui, "Back to all chats") || back;
                    ui.label("Saved WhatsApp");
                } else {
                    toggle_favourites = !favourites_toggle && button(ui, "Favourites");
                    if store.may_discover_archive() {
                        archive_toggle = button(ui, "Archived");
                    }
                    if store.is_workspace() {
                        linked_toggle = button(ui, "WhatsApp only");
                    }
                }
            });
        });
        if linked_toggle {
            state.linked = if state.linked.is_some() {
                None
            } else {
                Some(LinkedKind::All)
            };
            ui.memory_mut(|memory| memory.surrender_focus(search));
            ui.ctx().request_repaint();
        }
        if toggle_favourites || open_search {
            state.favourites = !state.favourites;
            store.select_favourites_tray(state.favourites);
            favourites_toggle = true;
            model.query.clear();
            ui.memory_mut(|memory| memory.surrender_focus(search));
            if open_search {
                state.filter = Filter::All;
                focus_search(ui.ctx());
            }
            ui.ctx().request_repaint();
        }
        if archive_toggle {
            state.archived = !state.archived;
            std::mem::swap(&mut model.query, &mut state.other_query);
            store.select_archive_tray(state.archived);
            ui.memory_mut(|memory| memory.surrender_focus(search));
            ui.ctx().request_repaint();
        }
    }
    let switched = if state.favourites {
        ui.indent("favourites-label", |ui| ui.label("Favourites"));
        false
    } else if state.archived {
        ui.indent("archive-scope-label", |ui| {
            ui.label("Archived locally");
        });
        false
    } else if let Some(linked) = &mut state.linked {
        let changed = linked_filters(ui, linked, interactive);
        let note = match *linked {
            LinkedKind::Unread => Some("Unread in this Workspace."),
            LinkedKind::Favourites => Some("Local to this Workspace. Manage in Chat preferences."),
            LinkedKind::Drafts => Some("Saved drafts in loaded chats. Search matches chat names."),
            _ => None,
        };
        if let Some(note) = note {
            ui.indent("linked-filter-policy", |ui| {
                ui.weak(note);
            });
        }
        changed
    } else {
        ui.add_enabled_ui(interactive, |ui| {
            filters(ui, &mut state.filter, model, durable.as_deref())
        })
        .inner
    };
    let filter = if state.archived || state.favourites || state.linked.is_some() {
        Filter::All
    } else {
        state.filter
    };
    ui.add_space(8.0);
    let reset = edited
        || escape
        || switched
        || archive_toggle
        || favourites_toggle
        || linked_toggle
        || reveal.is_some()
        || focus_all;
    if reset {
        state.cursor = None;
    }

    let needle = model.query.trim().to_lowercase();
    let linked_drafts = state.linked == Some(LinkedKind::Drafts);
    let mut visible_ids = None;
    let mut unread_unknown = false;
    if let Some(store) = &mut durable {
        #[cfg(target_os = "linux")]
        store.poll_whatsapp_draft_badges(ui.ctx());
        if state.favourites {
            store.favourites_page_controls(ui, interactive);
        } else if state.archived {
            store.archive_page_controls(ui);
        } else if state.linked.is_none() {
            store.local_chat_page_controls(ui);
        }
        if filter == Filter::Unread || state.linked == Some(LinkedKind::Unread) {
            let mut unknown = model.chats.iter().filter(|chat| {
                !store.archived_locally(chat.id)
                    && state
                        .linked
                        .is_none_or(|kind| kind.contains(store, chat.id))
                    && store.unread_badge(chat.id).is_none()
            });
            unread_unknown = unknown.clone().next().is_some();
            if unread_unknown {
                let notice = if unknown.any(|chat| store.unread_loading(chat.id)) {
                    "Checking local unread status…"
                } else {
                    "Unread status unavailable for some chats."
                };
                ui.indent("unread-status", |ui| {
                    ui.weak(notice);
                });
            }
        }
        if reset || focused_shortcut {
            store.cancel_pending_open();
        }
        let scope: BTreeSet<_> = if state.favourites {
            store.favourites_order().iter().copied().collect()
        } else {
            model
                .chats
                .iter()
                .filter(|chat| {
                    store.archive_contains(chat.id, state.archived)
                        && state
                            .linked
                            .is_none_or(|kind| kind.includes_list_row(store, chat.id))
                        && (filter != Filter::Groups || chat.group)
                        && (filter != Filter::Unread
                            || store.unread_badge(chat.id).is_some_and(Badge::visible))
                })
                .map(|chat| chat.id)
                .collect()
        };
        let search_ids = if needle.is_empty() || linked_drafts {
            Vec::new()
        } else {
            scope.iter().copied().collect()
        };
        if let Some(kind) = state.linked {
            // Drafts are a name filter, not a message or draft-content search.
            // An empty query also retires the previous tray's search results.
            let query = if scope.is_empty() || linked_drafts {
                ""
            } else {
                &model.query
            };
            store.update_whatsapp_inbox_search(
                query,
                kind.search_visibility(),
                search_ids,
                std::time::Instant::now(),
            );
        } else if state.archived || filter == Filter::All {
            store.update_partition_search(
                &model.query,
                state.archived,
                search_ids,
                std::time::Instant::now(),
            );
        } else {
            store.update_search(&model.query, false, search_ids, std::time::Instant::now());
        }
        visible_ids = Some(scope);
        if !needle.is_empty() && !linked_drafts {
            search_controls(ui, store);
        }
        if store.search_waiting() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(24));
        }
    }
    let paint_durable = durable.as_deref().map(|store| {
        // A quiet wake also keeps date labels correct if the app sits open
        // through local midnight, without polling on every idle frame.
        ui.ctx().request_repaint_after(activity_time::REFRESH);
        DurablePaint {
            store,
            clock: store.activity_clock(),
        }
    });
    let hits = durable.as_ref().map(|store| {
        if linked_drafts {
            &[][..]
        } else {
            store.search_rows()
        }
    });
    let mut rows = if hits.is_some() {
        project_rows(&model.chats, filter, &needle, hits, visible_ids.as_ref())
    } else {
        visible(&model.chats, filter, &needle)
    };
    if (state.archived || state.favourites)
        && needle.is_empty()
        && let Some(store) = durable.as_ref()
    {
        let order = if state.favourites {
            store.favourites_order()
        } else {
            store.archive_order()
        };
        let rank: BTreeMap<_, _> = order
            .iter()
            .enumerate()
            .map(|(index, id)| (*id, index))
            .collect();
        rows.sort_by_key(|row| {
            row.target(&model.chats)
                .and_then(|target| rank.get(&target.chat).copied())
                .unwrap_or(usize::MAX)
        });
    }
    let mut open = None;
    // An event collected against the previous scope must not act on a
    // different row just because the scope changed this frame.
    let navigate = interactive && !reset && !focused_shortcut;
    if navigate && (next || back) {
        let active = model.active_id().map(|chat| Target {
            chat,
            message: None,
        });
        open = step(&rows, &model.chats, active, back, true);
        state.cursor = open;
    } else if navigate && (up || down) {
        state.cursor = step(&rows, &model.chats, state.cursor, up, false);
    } else if navigate && enter {
        open = match state.cursor {
            Some(cursor) => rows
                .iter()
                .any(|r| r.target(&model.chats) == Some(cursor))
                .then_some(cursor),
            None => step(&rows, &model.chats, None, false, false),
        };
    }

    // One temporary position per window, Workspace and tray/filter. Queries
    // never enter this key or overwrite the resting position of a chat list.
    let anchor_id = state_id.with((
        "list-anchor",
        state.archived,
        state.favourites,
        state.linked,
        filter,
    ));
    let list_route = anchor_id.with(needle.is_empty());
    if (reset || rows.is_empty() || state.rendered.is_some_and(|list| list.route != list_route))
        && let Some(previous) = state.rendered.take()
    {
        // Retire any pending egui scroll animation or inertia on departure.
        egui::scroll_area::State::default().store(ui.ctx(), previous.area);
    }
    if reveal.is_some() {
        ui.data_mut(|data| data.remove::<ListAnchor>(anchor_id));
    }
    #[cfg(target_os = "linux")]
    let mut reveal_row = reveal;
    #[cfg(not(target_os = "linux"))]
    let reveal_row = reveal;
    #[cfg(target_os = "linux")]
    let visit_list =
        (!state.archived && !state.favourites && needle.is_empty()).then_some(list_route);
    #[cfg(target_os = "linux")]
    let current_visit = state.last_visit.filter(|visit| {
        Some(visit.list) == visit_list
            && visit.selection == shell::selection_generation(ui.ctx())
            && durable
                .as_deref()
                .zip(visible_ids.as_ref())
                .is_some_and(|(store, scope)| {
                    still_listed(visit.current, store, scope)
                        .is_some_and(|chat| model.active_id() == Some(chat))
                })
    });
    #[cfg(target_os = "linux")]
    if let Some(visit) = current_visit
        && let Some(previous) = visit
            .previous
            .filter(|route| route.account == visit.current.account && *route != visit.current)
        && let Some((store, scope)) = durable.as_deref().zip(visible_ids.as_ref())
        && let Some(chat) = still_listed(previous, store, scope)
        && let Some(row) = model.chats.iter().find(|row| row.id == chat)
    {
        let previous = ui
            .indent("previous-saved-inbox-chat", |ui| {
                ui.add_enabled(
                    navigate && open.is_none() && state.favourite_menu.is_none(),
                    egui::Button::new("Previous chat"),
                )
                .on_hover_text(format!("Return to {} in this list", row.name))
            })
            .inner;
        if crate::whatsapp_link::fresh_link_activation(ui.ctx(), &previous) {
            open = Some(Target {
                chat,
                message: None,
            });
            reveal_row = Some(chat);
        }
    }
    #[cfg(target_os = "linux")]
    let mut active_reveal = None;
    #[cfg(target_os = "linux")]
    if let Some(list) = state.rendered.filter(|list| list.route == list_route)
        && let Some(chat) = model.active_id()
        && visible_ids
            .as_ref()
            .is_some_and(|scope| scope.contains(&chat))
        && durable.as_deref().is_some_and(|store| {
            store.archive_contains(chat, state.archived)
                && store.whatsapp_saved_route(chat).is_some()
        })
        && list.chat_outside_clip(chat, &rows, &model.chats)
    {
        let show = ui
            .indent("show-active-saved-chat", |ui| {
                ui.add_enabled(
                    navigate && open.is_none() && state.favourite_menu.is_none(),
                    egui::Button::new("Show active chat in list"),
                )
            })
            .inner;
        if crate::whatsapp_link::fresh_link_activation(ui.ctx(), &show) {
            // Scroll this exact row; unlike a new open, this doesn't touch
            // the selection, history, search, or the existing draft.
            active_reveal = Some(Target {
                chat,
                message: None,
            });
        }
    }
    #[cfg(target_os = "linux")]
    let favourite_eligible = navigate
        && open.is_none()
        && !state.archived
        && !state.favourites
        && needle.is_empty()
        && ui.input(|input| input.focused);
    #[cfg(target_os = "linux")]
    let mut favourite_action = None;
    #[cfg(target_os = "linux")]
    let mut favourite_row_rendered = false;
    if rows.is_empty() {
        let has_search_status = !needle.is_empty()
            && !linked_drafts
            && durable.as_ref().is_some_and(|store| {
                store.search_waiting()
                    || store.search_error().is_some()
                    || store.search_more()
                    || store.search_has_unloaded_chats()
            });
        let archive_waiting = state.archived
            && durable
                .as_ref()
                .is_some_and(|store| store.archive_unfinished());
        let favourites_waiting = state.favourites
            && durable
                .as_ref()
                .is_some_and(|store| store.favourites_unfinished());
        let label = match filter {
            _ if state.linked == Some(LinkedKind::Unread) => {
                if needle.is_empty() {
                    "No unread WhatsApp chats"
                } else {
                    "No matches in unread WhatsApp chats"
                }
            }
            _ if state.linked == Some(LinkedKind::Favourites) => {
                if needle.is_empty() {
                    "No favourite WhatsApp chats"
                } else {
                    "No matches in favourite WhatsApp chats"
                }
            }
            _ if linked_drafts => {
                if needle.is_empty() {
                    "No saved drafts in loaded WhatsApp chats"
                } else {
                    "No matching WhatsApp chats with saved drafts"
                }
            }
            _ if state.linked.is_some() && !needle.is_empty() => {
                "No matching saved WhatsApp chats or messages"
            }
            _ if state.linked == Some(LinkedKind::Direct) => "No saved WhatsApp direct chats",
            _ if state.linked == Some(LinkedKind::Groups) => "No saved WhatsApp groups",
            _ if state.linked.is_some() => "No saved WhatsApp chats",
            _ if state.favourites => "No Favourites yet",
            _ if state.archived && needle.is_empty() => "No archived chats",
            _ if state.archived
                && durable
                    .as_ref()
                    .is_some_and(|store| store.more_archived_chats()) =>
            {
                "No matches in loaded archived chats"
            }
            _ if state.archived => "No matching archived chats or messages",
            _ if !needle.is_empty()
                && durable
                    .as_deref()
                    .is_some_and(DurableText::has_more_local_chats) =>
            {
                "No matches in loaded chats"
            }
            _ if !needle.is_empty() => "No matching chats or messages",
            Filter::All => "No chats yet",
            Filter::Unread => "No unread chats",
            Filter::Groups => "No group chats",
        };
        if !has_search_status && !archive_waiting && !favourites_waiting && !unread_unknown {
            ui.painter().text(
                ui.available_rect_before_wrap().center(),
                Align2::CENTER_CENTER,
                label,
                FontId::proportional(14.0),
                shell::palette(model.dark).muted,
            );
        }
    } else {
        let mut area = egui::ScrollArea::vertical()
            .id_salt(("inbox-list", list_route))
            .auto_shrink([false, false]);
        if state.rendered.is_none() {
            // Set only the initial offset. Explicit reveal, keyboard navigation
            // and the user's wheel/drag are still handled by the live area.
            let anchor = ui.data(|data| data.get_temp::<ListAnchor>(anchor_id));
            let offset = anchor
                .filter(|_| needle.is_empty() && reveal.is_none())
                .and_then(|saved| saved.resolve(&rows, &model.chats, ui.available_height()))
                .unwrap_or_default();
            area = area.vertical_scroll_offset(offset);
        }
        let output = area.show_viewport(ui, |ui, viewport| {
            let origin = ui.max_rect().min;
            #[cfg(target_os = "linux")]
            let clip = viewport.intersect(ui.clip_rect().translate(-origin.to_vec2()));
            let width = ui.available_width();
            let mut y = 0.0;
            for &row in &rows {
                let height = row.height();
                let rect = Rect::from_min_size(origin + vec2(0.0, y), vec2(width, height));
                let target = row.target(&model.chats);
                let current = state.cursor.is_some() && target == state.cursor;
                if current && (up || down || next || back) {
                    ui.scroll_to_rect(rect, None);
                }
                let reveal = reveal_row.is_some_and(|chat| {
                    target
                        == Some(Target {
                            chat,
                            message: None,
                        })
                });
                #[cfg(target_os = "linux")]
                let reveal = reveal
                    || (matches!(row, Row::Chat(_))
                        && active_reveal.is_some()
                        && target == active_reveal
                        && clip.height() > 0.0
                        && clip.width() > 0.0
                        && (y + height <= clip.top() || y >= clip.bottom()));
                if reveal {
                    ui.scroll_to_rect(rect, Some(egui::Align::Center));
                }
                // Only visible rows incur text layout, painting and interaction costs.
                if y + height > viewport.top() && y < viewport.bottom() {
                    if let Row::Heading(label, count) = row {
                        ui.painter().text(
                            rect.left_center() + vec2(INSET, 0.0),
                            Align2::LEFT_CENTER,
                            {
                                let label = match (state.linked.is_some(), label) {
                                    (true, "Chats") => "WhatsApp direct chats",
                                    (true, "Groups") => "WhatsApp groups",
                                    (true, "Messages") => "Saved WhatsApp messages",
                                    _ => label,
                                };
                                format!("{label} · {count}")
                            },
                            FontId::proportional(13.0),
                            shell::palette(model.dark).accent,
                        );
                    } else if let Some(target) = target {
                        let id = layout_id.with(target);
                        let response = ui
                            .interact(rect.shrink2(vec2(8.0, 1.0)), id, Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand);
                        paint_row(
                            ui,
                            model,
                            row,
                            &response,
                            current && focused,
                            if linked_drafts { "" } else { &needle },
                            paint_durable.as_ref(),
                        );
                        #[cfg(target_os = "linux")]
                        if favourite_eligible
                            && matches!(row, Row::Chat(_))
                            && model.active_id() == Some(target.chat)
                            && let Some(choice) = paint_durable
                                .as_ref()
                                .and_then(|paint| paint.store.sidebar_favourite(target.chat))
                        {
                            favourite_row_rendered = true;
                            let popup = list_route.with(("local-favourite", target.chat));
                            favourite_action = favourite_menu(
                                ui,
                                &response,
                                popup,
                                choice,
                                &mut state.favourite_menu,
                            );
                        }
                        if navigate && response.clicked() {
                            open = Some(target);
                        }
                    }
                }
                y += height;
            }
            ui.set_height(y);
            #[cfg(target_os = "linux")]
            {
                clip
            }
        });
        state.rendered = Some(RenderedList {
            route: list_route,
            area: output.id,
            #[cfg(target_os = "linux")]
            clip: output.inner,
        });
        if needle.is_empty() {
            let anchor = ListAnchor::capture(&rows, &model.chats, output.state.offset.y);
            ui.data_mut(|data| {
                if let Some(anchor) = anchor {
                    data.insert_temp(anchor_id, anchor);
                } else {
                    data.remove::<ListAnchor>(anchor_id);
                }
            });
        }
    }
    #[cfg(target_os = "linux")]
    {
        if !favourite_row_rendered || open.is_some() {
            close_favourite_menu(ui.ctx(), &mut state.favourite_menu);
        } else if let Some(choice) = favourite_action
            && let Some(store) = &mut durable
        {
            store.apply_sidebar_favourite(choice);
        }
    }
    let ordinary_all = durable.is_some()
        && state.filter == Filter::All
        && !state.archived
        && !state.favourites
        && state.linked.is_none();
    if let Some(target) = open.filter(|target| {
        visible_ids
            .as_ref()
            .is_none_or(|ids| ids.contains(&target.chat))
    }) {
        state.cursor = Some(target);
        if let Some(store) = durable {
            if model.active != target.chat || target.message.is_none() {
                store.clear_history_view();
            }
            #[cfg(target_os = "linux")]
            let before = shell::selection_generation(ui.ctx());
            shell::open_saved_chat(ui, model, target.chat);
            #[cfg(target_os = "linux")]
            {
                let selection = shell::selection_generation(ui.ctx());
                state.last_visit =
                    visit_list
                        .zip(visible_ids.as_ref())
                        .and_then(|(list, scope)| {
                            if selection == before
                                || target.message.is_some()
                                || model.active_id() != Some(target.chat)
                            {
                                return None;
                            }
                            let route = store.whatsapp_saved_route(target.chat)?;
                            still_listed(route, store, scope)?;
                            let previous = current_visit
                                .filter(|visit| visit.current.account == route.account)
                                .and_then(|visit| {
                                    if visit.current == route {
                                        visit.previous
                                    } else {
                                        Some(visit.current)
                                    }
                                });
                            Some(SavedChatVisit {
                                list,
                                selection,
                                current: route,
                                previous,
                            })
                        });
            }
            if let Some(message) = target.message {
                store.open_search_hit(target.chat, message);
            }
        } else {
            shell::open_chat(ui, model, target.chat);
            model.jump_to = target.message;
        }
    }
    let route = inbox_input_id(ui.ctx(), "ordinary-all-route");
    let linked_route = inbox_input_id(ui.ctx(), "linked-kind");
    ui.data_mut(|data| {
        if let Some(kind) = state.linked {
            data.insert_temp(linked_route, kind);
        } else {
            data.remove::<LinkedKind>(linked_route);
        }
        data.insert_temp(state_id, state);
        data.insert_temp(route, ordinary_all);
    });
}

fn search_controls(ui: &mut egui::Ui, store: &mut DurableText) {
    let pending = store.search_waiting();
    let retry = store.search_error().is_some();
    let unloaded = store.search_has_unloaded_chats();
    if !(pending || retry || unloaded || store.search_more() || store.search_capped()) {
        return;
    }
    ui.indent("durable-search-controls", |ui| {
        if let Some(error) = store.search_error() {
            ui.weak(error);
        } else if pending {
            ui.weak("Searching saved messages…");
        } else if store.search_capped() {
            ui.weak("Showing 200 message matches. Refine your search for more.");
        }
        if unloaded {
            ui.weak("Some matches are in chats not loaded yet.");
        }
        let clicked = if retry && store.search_can_retry() {
            ui.button("Retry search").clicked()
        } else if store.search_more() {
            ui.button("More messages").clicked()
        } else {
            false
        };
        if clicked {
            store.continue_search();
            ui.ctx().request_repaint();
        }
    });
}

fn search_bar(
    ui: &mut egui::Ui,
    id: egui::Id,
    model: &mut Model,
    durable: bool,
    linked: Option<LinkedKind>,
) -> bool {
    let p = shell::palette(model.dark);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::hover());
    let rect = rect.shrink2(vec2(INSET, 0.0));
    let p0 = rect.left_center() + vec2(18.0, -1.0);
    let stroke = Stroke::new(1.6_f32, p.muted);
    ui.painter().rect_filled(rect, 11, p.hover);
    ui.painter().circle_stroke(p0, 5.8, stroke);
    ui.painter()
        .line_segment([p0 + vec2(4.0, 4.0), p0 + vec2(8.5, 8.5)], stroke);
    let input = Rect::from_min_max(rect.min + vec2(36.0, 0.0), rect.max - vec2(40.0, 0.0));
    let field = ui
        .interact(rect, id.with("focus"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::Text);
    field.widget_info(|| {
        WidgetInfo::labeled(
            WidgetType::Button,
            ui.is_enabled(),
            match linked {
                Some(LinkedKind::Drafts) => "Find chats with saved drafts (Ctrl+K)",
                Some(_) => "Focus saved WhatsApp search (Ctrl+K)",
                None => "Focus search (Ctrl+K)",
            },
        )
    });
    let edit = ui.put(
        input,
        egui::TextEdit::singleline(&mut model.query)
            .char_limit(if durable { 512 } else { usize::MAX })
            .id(id)
            .font(FontId::proportional(16.0))
            .vertical_align(egui::Align::Center)
            .text_color(p.ink)
            .frame(false)
            .hint_text(
                egui::RichText::new(match linked {
                    Some(LinkedKind::Drafts) => "Find chats with drafts",
                    Some(_) => "Search saved WhatsApp",
                    None => "Search chats or messages",
                })
                .color(p.muted),
            )
            .margin(egui::Margin::ZERO)
            .desired_width(input.width()),
    );
    if field.clicked() {
        edit.request_focus();
    }
    if edit.has_focus() {
        ui.painter()
            .rect_stroke(rect, 11, Stroke::new(1.3_f32, p.accent), StrokeKind::Inside);
    }
    let end = rect.right_center() - vec2(20.0, 0.0);
    if model.query.is_empty() {
        if !edit.has_focus() {
            ui.painter().text(
                end - vec2(5.0, 0.0),
                Align2::CENTER_CENTER,
                "Ctrl K",
                FontId::proportional(11.0),
                p.muted,
            );
        }
    } else {
        let clear = ui
            .interact(
                Rect::from_center_size(end, vec2(32.0, 32.0)),
                id.with("clear"),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text("Clear search");
        clear.widget_info(|| WidgetInfo::labeled(WidgetType::Button, true, "Clear search"));
        for delta in [vec2(4.5, 4.5), vec2(4.5, -4.5)] {
            ui.painter()
                .line_segment([end - delta, end + delta], stroke);
        }
        if clear.clicked() {
            model.query.clear();
            edit.request_focus();
            return true;
        }
    }
    edit.changed()
}

fn linked_filters(ui: &mut egui::Ui, selected: &mut LinkedKind, interactive: bool) -> bool {
    ui.indent("whatsapp-inbox-kinds", |ui| {
        ui.horizontal_wrapped(|ui| {
            let mut changed = false;
            for (kind, label) in [
                (LinkedKind::All, "All"),
                (LinkedKind::Unread, "Unread"),
                (LinkedKind::Favourites, "Favourites"),
                #[cfg(target_os = "linux")]
                (LinkedKind::Drafts, "Drafts"),
                (LinkedKind::Direct, "Direct"),
                (LinkedKind::Groups, "Groups"),
            ] {
                let active = *selected == kind;
                if ui
                    .add_enabled_ui(interactive, |ui| ui.selectable_label(active, label))
                    .inner
                    .clicked()
                    && !active
                {
                    *selected = kind;
                    changed = true;
                }
            }
            changed
        })
        .inner
    })
    .inner
}

fn filters(
    ui: &mut egui::Ui,
    active: &mut Filter,
    model: &Model,
    durable: Option<&DurableText>,
) -> bool {
    let p = shell::palette(model.dark);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 32.0), Sense::hover());
    let mut x = rect.left() + INSET;
    let mut changed = false;
    let unread = model
        .chats
        .iter()
        .filter(|chat| {
            durable.map_or(chat.unread != 0, |store| {
                store.archive_contains(chat.id, false)
                    && store.unread_badge(chat.id).is_some_and(Badge::visible)
            })
        })
        .count();
    for (filter, label) in [
        (Filter::All, "All"),
        (Filter::Unread, "Unread"),
        (Filter::Groups, "Groups"),
    ] {
        let text = if filter == Filter::Unread && unread > 0 {
            if unread > 999 {
                "Unread  999+".into()
            } else {
                format!("Unread  {unread}")
            }
        } else {
            label.to_owned()
        };
        let selected = *active == filter;
        let galley = ui.painter().layout_no_wrap(
            text,
            FontId::proportional(13.0),
            if selected { p.on_accent } else { p.ink },
        );
        let pill = Rect::from_min_size(
            pos2(x, rect.top()),
            vec2(galley.size().x + 26.0, rect.height()),
        );
        let response = ui
            .interact(
                pill,
                ui.make_persistent_id(("filter", label)),
                Sense::click(),
            )
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        response.widget_info(|| {
            WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label)
        });
        let fill = if selected {
            p.accent
        } else if response.hovered() {
            p.hover
        } else {
            p.surface
        };
        ui.painter().rect_filled(pill, 16, fill);
        if !selected || response.has_focus() {
            ui.painter().rect_stroke(
                pill,
                16,
                Stroke::new(
                    1.0_f32,
                    if response.has_focus() {
                        p.accent
                    } else {
                        p.stroke
                    },
                ),
                StrokeKind::Inside,
            );
        }
        ui.painter()
            .galley(pill.center() - galley.size() / 2.0, galley, p.ink);
        if !selected && response.clicked() {
            *active = filter;
            changed = true;
        }
        x = pill.right() + 7.0;
    }
    changed
}

struct DurablePaint<'a> {
    store: &'a DurableText,
    clock: FrameClock<'a>,
}

fn paint_row(
    ui: &egui::Ui,
    model: &Model,
    row: Row,
    response: &egui::Response,
    cursor: bool,
    needle: &str,
    durable: Option<&DurablePaint<'_>>,
) {
    let (chat, hit) = match row {
        Row::Chat(c) => (&model.chats[c], None),
        Row::Message(c, m) => (&model.chats[c], Some(&model.chats[c].messages[m])),
        Row::Durable(index, target) => {
            let Some(chat) = model.chats.iter().find(|chat| chat.id == target.chat) else {
                return;
            };
            let Some(hit) = durable.and_then(|paint| paint.store.search_rows().get(index)) else {
                return;
            };
            (chat, Some(&hit.message))
        }
        Row::Heading(..) => return,
    };
    let selected = model.active == chat.id && hit.is_none();
    let badge = if hit.is_some() {
        Badge::None
    } else if let Some(paint) = durable {
        paint.store.unread_badge(chat.id).unwrap_or(Badge::None)
    } else if chat.unread > 0 {
        Badge::Count(chat.unread)
    } else {
        Badge::None
    };
    let unread = badge.visible();
    let linked = durable.is_some_and(|paint| paint.store.is_whatsapp_chat(chat.id));
    let draft = hit.is_none() && !linked && !chat.draft.trim().is_empty();
    #[cfg(target_os = "linux")]
    let linked_draft = hit.is_none()
        && needle.is_empty()
        && linked
        && durable.is_some_and(|paint| paint.store.has_saved_whatsapp_draft(chat.id));
    #[cfg(not(target_os = "linux"))]
    let linked_draft = false;
    let message = hit.or_else(|| chat.messages.last());
    let preview = if draft {
        format!("Draft: {}", excerpt(&chat.draft, ""))
    } else if let Some(msg) = message {
        let text = excerpt(&msg.text, if hit.is_some() { needle } else { "" });
        if msg.mine || chat.group {
            format!("{}: {text}", msg.author)
        } else {
            text
        }
    } else if durable.is_some_and(|paint| paint.store.group_has_saved_history(chat.id)) {
        "Saved group history".to_owned()
    } else {
        "No messages yet".to_owned()
    };
    let activity = durable.and_then(|paint| message?.created_ms.map(|ms| paint.clock.format(ms)));
    let exact_time = activity.as_ref().and_then(|time| time.exact_utc.as_deref());
    let time = activity.as_ref().map_or_else(
        || {
            message.map_or("", |msg| {
                if msg.day == "Today" {
                    &*msg.time
                } else {
                    &*msg.day
                }
            })
        },
        |time| time.label.as_str(),
    );
    if let Some(iso) = exact_time {
        response.clone().on_hover_text(iso);
    }
    response.widget_info(|| {
        let mut label = match badge {
            Badge::Count(count) => format!("{}, {} unread, {}", chat.name, count, preview),
            Badge::Manual => format!("{}, marked unread locally, {}", chat.name, preview),
            Badge::None => format!("{}, {}", chat.name, preview),
        };
        if linked_draft {
            label.push_str(", saved draft");
        }
        if let Some(iso) = exact_time {
            use std::fmt::Write as _;
            let _ = write!(label, ", message time {iso}");
        }
        WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, label)
    });

    let p = shell::palette(model.dark);
    let painter = ui.painter();
    let rect = response.rect;
    if selected || response.hovered() {
        painter.rect_filled(rect, 12, if selected { p.tint } else { p.hover });
    }
    if cursor || response.has_focus() {
        painter.rect_stroke(rect, 12, Stroke::new(1.4_f32, p.accent), StrokeKind::Inside);
    }

    let center = rect.left_center() + vec2(35.0, 0.0);
    shell::avatar(painter, center, 23.0, chat, model.dark);
    let left = center.x + 35.0;
    let right = rect.right() - 12.0;
    let title_y = center.y - 10.5;
    let preview_y = center.y + 11.0;
    let stamp = painter.text(
        pos2(right, title_y),
        Align2::RIGHT_CENTER,
        time,
        FontId::proportional(12.0),
        if unread { p.accent } else { p.muted },
    );
    line(
        painter,
        pos2(left, title_y),
        stamp.left() - left - 8.0,
        &chat.name,
        15.5,
        p.ink,
        Some((needle, &p)),
    );

    let mut end = right;
    if let Badge::Count(count) = badge {
        let count = if count > 99 {
            "99+".into()
        } else {
            count.to_string()
        };
        let badge = painter.layout_no_wrap(count, FontId::proportional(11.5), p.on_accent);
        let width = (badge.size().x + 10.0).max(19.0);
        let pill = Rect::from_center_size(pos2(right - width / 2.0, preview_y), vec2(width, 19.0));
        painter.rect_filled(pill, 10, p.accent);
        painter.galley(pill.center() - badge.size() / 2.0, badge, p.on_accent);
        end -= width + 8.0;
    } else if badge == Badge::Manual {
        painter.circle_filled(pos2(right - 4.0, preview_y), 4.0, p.accent);
        end -= 14.0;
    }
    if hit.is_none() && chat.pinned {
        let point = pos2(end - 7.0, preview_y);
        let stroke = Stroke::new(1.45_f32, p.muted);
        for (start, finish) in [
            ((-3.0, -6.0), (3.0, -6.0)),
            ((-2.0, -6.0), (-2.0, -2.0)),
            ((2.0, -6.0), (2.0, -2.0)),
            ((-2.0, -2.0), (-4.5, 1.0)),
            ((2.0, -2.0), (4.5, 1.0)),
            ((-4.5, 1.0), (4.5, 1.0)),
            ((0.0, 1.0), (0.0, 6.0)),
        ] {
            painter.line_segment(
                [
                    point + vec2(start.0, start.1),
                    point + vec2(finish.0, finish.1),
                ],
                stroke,
            );
        }
        end -= 20.0;
    }
    if hit.is_none() && chat.muted {
        let point = pos2(end - 7.0, preview_y);
        painter.add(egui::Shape::convex_polygon(
            vec![
                point + vec2(-6.0, -2.0),
                point + vec2(0.0, -5.5),
                point + vec2(0.0, 5.5),
                point + vec2(-6.0, 2.0),
            ],
            p.muted,
            Stroke::NONE,
        ));
        for sign in [-1.0, 1.0] {
            painter.line_segment(
                [
                    point + vec2(3.0, -2.0 * sign),
                    point + vec2(7.0, 2.0 * sign),
                ],
                Stroke::new(1.3_f32, p.muted),
            );
        }
        end -= 20.0;
    }
    if linked_draft {
        let label = painter.layout_no_wrap("Draft".into(), FontId::proportional(11.5), p.accent);
        let width = label.size().x + 10.0;
        if end - width >= left {
            let pill =
                Rect::from_center_size(pos2(end - width / 2.0, preview_y), vec2(width, 19.0));
            painter.rect_filled(pill, 7, p.accent.gamma_multiply(0.12));
            painter.galley(pill.center() - label.size() / 2.0, label, p.accent);
            end -= width + 7.0;
        }
    }
    let color = if draft {
        p.accent
    } else if unread {
        p.ink
    } else {
        p.muted
    };
    line(
        painter,
        pos2(left, preview_y),
        end - left,
        &preview,
        13.5,
        color,
        hit.map(|_| (needle, &p)),
    );
}

fn line(
    painter: &egui::Painter,
    start: Pos2,
    width: f32,
    text: &str,
    size: f32,
    color: Color32,
    highlight: Option<(&str, &shell::Palette)>,
) {
    if width <= 0.0 {
        return;
    }
    let mut job = egui::text::LayoutJob::default();
    let plain = egui::TextFormat::simple(FontId::proportional(size), color);
    if let Some((needle, palette)) = highlight
        && let Some(hit) = match_range(text, needle)
    {
        job.append(&text[..hit.start], 0.0, plain.clone());
        job.append(
            &text[hit.clone()],
            0.0,
            egui::TextFormat {
                color: palette.accent,
                background: palette.tint,
                ..plain.clone()
            },
        );
        job.append(&text[hit.end..], 0.0, plain);
    } else {
        job.append(text, 0.0, plain);
    }
    job.wrap.max_width = width;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = painter.layout_job(job);
    painter.galley(start - vec2(0.0, galley.size().y / 2.0), galley, color);
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, RawInput};

    #[test]
    fn sections_are_disjoint_and_filters_also_scope_messages() {
        let mut m = Model::default();
        m.chats.truncate(2);
        let [direct, group] = m.chats.as_mut_slice() else {
            panic!()
        };
        direct.group = false;
        group.group = true;
        direct.unread = 0;
        group.unread = 3;
        for chat in [direct, group] {
            chat.name = "AlPha".to_owned();
            chat.messages.truncate(2);
            for msg in &mut chat.messages {
                msg.text = "ALPHA".to_owned();
            }
        }
        assert_eq!(
            visible(&m.chats, Filter::All, "alpha"),
            [
                Row::Heading("Chats", 1),
                Row::Chat(0),
                Row::Heading("Groups", 1),
                Row::Chat(1),
                Row::Heading("Messages", 4),
                Row::Message(0, 1),
                Row::Message(0, 0),
                Row::Message(1, 1),
                Row::Message(1, 0),
            ]
        );
        for filter in [Filter::Unread, Filter::Groups] {
            assert_eq!(
                visible(&m.chats, filter, "alpha"),
                [
                    Row::Heading("Groups", 1),
                    Row::Chat(1),
                    Row::Heading("Messages", 2),
                    Row::Message(1, 1),
                    Row::Message(1, 0),
                ]
            );
            assert_eq!(visible(&m.chats, filter, ""), [Row::Chat(1)]);
        }
        assert!(visible(&m.chats, Filter::All, "missing").is_empty());
    }

    #[test]
    fn cursor_skips_headings_and_tracks_identity_after_reordering() {
        let mut m = Model::default();
        let id = m.chats[1].id;
        let mut rows = vec![
            Row::Heading("Chats", 2),
            Row::Chat(0),
            Row::Chat(1),
            Row::Heading("Messages", 1),
            Row::Message(0, 0),
        ];
        let hit = step(&rows, &m.chats, None, true, false).unwrap();
        assert!(hit.message.is_some());
        assert_eq!(
            step(&rows, &m.chats, Some(hit), false, false),
            rows[1].target(&m.chats)
        );
        assert_eq!(step(&rows, &m.chats, None, true, true).unwrap().chat, id);
        m.chats.swap(0, 1);
        rows[4] = Row::Message(1, 0);
        assert_eq!(
            step(&rows, &m.chats, Some(hit), false, false).unwrap().chat,
            id
        );
        assert_eq!(step(&[], &m.chats, Some(hit), false, false), None);
    }

    #[test]
    fn long_multibyte_search_excerpts_are_single_line_and_include_context() {
        let long = format!("{}İstanbul\nCAFÉ {}", "🫛".repeat(200), "z".repeat(500));
        assert_eq!(&long[match_range(&long, "café").unwrap()], "CAFÉ");
        assert_eq!(&long[match_range(&long, "i").unwrap()], "İ");
        let text = excerpt(&long, "café");
        assert!(text.starts_with('…'));
        assert!(text.contains("CAFÉ"));
        assert!(!text.contains('\n'));
        assert_eq!(text.chars().count(), 141);
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }
    }

    fn frame(ctx: &Context, model: &mut Model, events: Vec<Event>) -> egui::FullOutput {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(308.0, 430.0))),
            events,
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| show(ui, model));
        })
    }

    #[test]
    fn narrow_inbox_opens_the_exact_matching_message_from_the_keyboard() {
        for dark in [false, true] {
            let ctx = Context::default();
            let mut m = Model::default();
            m.dark = dark;
            let expected = m.chats[1].messages[0].id;
            m.chats[1].messages[0].text = "A lighthouse on the island".into();
            m.chats[1].messages[1].text = "That lighthouse".into();
            frame(&ctx, &mut m, vec![]);
            frame(&ctx, &mut m, vec![key(Key::K, Modifiers::COMMAND)]);
            frame(&ctx, &mut m, vec![Event::Text("LIGHTHOUSE".into())]);
            assert_eq!(m.query, "LIGHTHOUSE");
            for _ in 0..2 {
                frame(&ctx, &mut m, vec![key(Key::ArrowDown, Modifiers::NONE)]);
            }
            frame(&ctx, &mut m, vec![key(Key::Enter, Modifiers::NONE)]);
            assert_eq!(m.active, m.chats[1].id);
            assert_eq!(m.jump_to, Some(expected));
            assert_eq!(m.selected().unread, 0);
        }
    }

    #[test]
    fn pointer_filter_and_clear_do_not_open_a_chat_or_lose_drafts() {
        let ctx = Context::default();
        let mut m = Model::default();
        let original = m.active;
        m.selected_mut().draft = "Still writing".into();
        let click = |m: &mut Model, pos| {
            for pressed in [true, false] {
                frame(
                    &ctx,
                    m,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: egui::PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        };
        frame(&ctx, &mut m, vec![]);
        click(&mut m, pos2(190.0, 80.0)); // Groups filter
        click(&mut m, pos2(38.0, 32.0)); // Magnifier
        let out = frame(&ctx, &mut m, vec![Event::Text("not present".into())]);
        assert!(out.shapes.iter().any(|shape| matches!(&shape.shape, egui::Shape::Text(t) if t.galley.text() == "No matching chats or messages")));
        click(&mut m, pos2(268.0, 32.0));
        assert!(m.query.is_empty());
        frame(&ctx, &mut m, vec![Event::Text("abc".into())]);
        assert_eq!(m.query, "abc");
        frame(&ctx, &mut m, vec![key(Key::Escape, Modifiers::NONE)]);
        assert_eq!(m.active, original);
        assert_eq!(m.selected().draft, "Still writing");
        assert!(m.query.is_empty());
        click(&mut m, pos2(92.0, 140.0));
        assert!(m.selected().group);
        assert_ne!(m.active, original);
    }

    #[test]
    fn large_inbox_paints_only_visible_rows_and_can_cycle_both_ways() {
        let ctx = Context::default();
        let mut m = Model::default();
        let template = m.chats[1].clone();
        for id in 100..10_100 {
            m.chats.push(Chat {
                id,
                ..template.clone()
            });
        }
        let output = frame(&ctx, &mut m, vec![]);
        assert!(output.shapes.len() < 300);
        frame(
            &ctx,
            &mut m,
            vec![key(Key::Tab, Modifiers::CTRL | Modifiers::SHIFT)],
        );
        assert_eq!(m.active, 10_099);
        frame(&ctx, &mut m, vec![key(Key::Tab, Modifiers::CTRL)]);
        assert_eq!(m.active, m.chats[0].id);
    }

    #[test]
    fn sqlite_sidebar_displays_local_activity_and_exposes_exact_utc_on_hover_and_click() {
        use jiff::{Timestamp, tz::TimeZone};
        use wasabi_backend::{SendText, Store};

        let root = tempfile::tempdir().unwrap();
        let profile = root.path().join("sidebar-time");
        drop(shell::Studio::open_durable(&profile).unwrap());
        let zone = TimeZone::try_system().unwrap_or(TimeZone::UTC);
        let now = Timestamp::now().to_zoned(zone);
        let yesterday = now.yesterday().unwrap();
        let old = "2020-12-31T23:59:59.432Z".parse::<Timestamp>().unwrap();
        let fixture = [(3, old), (2, yesterday.timestamp()), (1, now.timestamp())];
        let mut store = Store::open(&profile).unwrap();
        for (conversation, timestamp) in fixture {
            store
                .enqueue_text(SendText {
                    conversation,
                    request_key: &format!("stamp-{conversation}"),
                    text: "Local timestamp fixture",
                    reply_to: None,
                    now_ms: timestamp.as_millisecond(),
                })
                .unwrap();
        }
        drop(store);
        let mut app = shell::Studio::open_durable(&profile).unwrap();
        assert_eq!(app.model.chats[0].id, 1);

        let ctx = Context::default();
        let expected_today = format!("{:02}:{:02}", now.hour(), now.minute());
        let old_local = old
            .to_zoned(TimeZone::try_system().unwrap_or(TimeZone::UTC))
            .date()
            .to_string();
        let exact = old.to_string();
        let draw = |app: &mut shell::Studio, time, events| {
            ctx.run(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280., 800.))),
                    time: Some(time),
                    events,
                    ..Default::default()
                },
                |ctx| app.show(ctx),
            )
        };
        fn locate(
            output: &egui::FullOutput,
            needle: &str,
            in_sidebar: bool,
            prefix: bool,
        ) -> Option<Pos2> {
            fn find(
                shape: &egui::Shape,
                needle: &str,
                in_sidebar: bool,
                prefix: bool,
            ) -> Option<Pos2> {
                match shape {
                    egui::Shape::Text(text)
                        if (!in_sidebar || (250. ..392.).contains(&text.pos.x))
                            && if prefix {
                                text.galley.text().starts_with(needle)
                            } else {
                                text.galley.text() == needle
                            } =>
                    {
                        Some(text.pos + text.galley.size() / 2.)
                    }
                    egui::Shape::Vec(inner) => inner
                        .iter()
                        .find_map(|s| find(s, needle, in_sidebar, prefix)),
                    _ => None,
                }
            }
            output
                .shapes
                .iter()
                .find_map(|shape| find(&shape.shape, needle, in_sidebar, prefix))
        }

        draw(&mut app, 0., vec![]);
        let display = draw(&mut app, 0.1, vec![]);
        let today_at = locate(&display, &expected_today, true, true).unwrap();
        let yesterday_at = locate(&display, "Yesterday", true, false).unwrap();
        let old_at = locate(&display, &old_local, true, false).unwrap();
        assert!(today_at.y < yesterday_at.y && yesterday_at.y < old_at.y);
        assert!(locate(&display, &exact, false, false).is_none());

        draw(&mut app, 0.2, vec![Event::PointerMoved(old_at)]);
        draw(&mut app, 0.8, vec![]);
        let hover = draw(&mut app, 1., vec![]);
        assert!(locate(&hover, &exact, false, false).is_some());

        let mut output = None;
        for (time, pressed) in [(1.1, true), (1.2, false)] {
            let frame = draw(
                &mut app,
                time,
                vec![Event::PointerButton {
                    pos: old_at,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                }],
            );
            output = Some(frame);
        }
        assert!(output.unwrap().platform_output.events.iter().any(|event| {
            matches!(event, egui::output::OutputEvent::Clicked(widget) if widget.label.as_ref().is_some_and(|label| label.contains(&exact)))
        }));

        // The accurate timestamp is a derived SQLite field and can never
        // enter the unrelated JSON preview's snapshot.
        let message = app.model.selected().messages.first().unwrap();
        assert_eq!(message.created_ms, Some(old.as_millisecond()));
        let json = serde_json::to_value(message).unwrap();
        assert!(json.get("created_ms").is_none());
        let restored: crate::model::Message = serde_json::from_value(json).unwrap();
        assert!(restored.created_ms.is_none());
    }
}
