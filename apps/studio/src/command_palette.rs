//! Keyboard-first actions over conversations available in the current Studio profile.
use crate::{model::Model, shell::Palette};
use eframe::egui::{
    self, Align, Align2, Color32, Context, Event, FontId, Id, Key, Layout, Modifiers, Rect,
    RichText, Sense, Stroke, Vec2, WidgetInfo, WidgetType, vec2,
};

const MAX_RESULTS: usize = 8;
const MAX_QUERY_CHARS: usize = 120;
const SHORTCUT: Modifiers = Modifiers::COMMAND.plus(Modifiers::SHIFT);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    OpenChat(u64),
    FocusGlobalSearch,
    FocusActiveSearch,
}

#[derive(Clone, Default)]
struct State {
    query: String,
    selected: Option<Action>,
    previous_focus: Option<Id>,
    composing: bool,
    guide: Option<GuideOrigin>,
}

#[derive(Clone, Copy)]
enum GuideOrigin {
    Workspace,
    Palette,
}

struct Item<'a> {
    action: Action,
    title: &'a str,
    description: &'static str,
    keywords: &'static str,
}

const COMMANDS: [Item<'static>; 2] = [
    Item {
        action: Action::FocusGlobalSearch,
        title: "Search messages",
        description: "Search across conversations",
        keywords: "global inbox history sqlite search messages conversation",
    },
    Item {
        action: Action::FocusActiveSearch,
        title: "Find in this chat",
        description: "Search messages loaded in this conversation",
        keywords: "find active current chat conversation search messages loaded",
    },
];

fn state_id() -> Id {
    Id::new("studio-command-palette")
}

pub(crate) fn is_open(ctx: &Context) -> bool {
    ctx.data(|data| data.get_temp::<State>(state_id()).is_some())
}

fn query_id() -> Id {
    state_id().with("query")
}

#[cfg(test)]
fn matching<'a>(model: &'a Model, query: &str) -> Vec<Item<'a>> {
    matching_visible(model, query, |_| true)
}

fn matching_visible<'a>(
    model: &'a Model,
    query: &str,
    can_open: impl Fn(u64) -> bool,
) -> Vec<Item<'a>> {
    let folded = query.to_lowercase();
    let words: Vec<_> = folded.split_whitespace().collect();
    let mut items = Vec::with_capacity(MAX_RESULTS);
    for command in COMMANDS {
        if words.iter().all(|word| command.keywords.contains(word))
            && (command.action != Action::FocusActiveSearch
                || model
                    .chats
                    .iter()
                    .any(|chat| chat.id == model.active && can_open(chat.id)))
        {
            items.push(command);
        }
    }

    // Test the tokens against each actual chat without copying/sorting the inbox.
    // The native inbox order is already canonical, so the first bounded matches
    // are useful within the caller's current conversation scope.
    for chat in &model.chats {
        if items.len() == MAX_RESULTS {
            break;
        }
        if !can_open(chat.id) {
            continue;
        }
        let name = chat.name.to_lowercase();
        let kind = if chat.group { "group" } else { "direct" };
        let navigation = "open conversation go to";
        if words.iter().all(|word| {
            name.contains(word)
                || kind.contains(word)
                || navigation.split_whitespace().any(|term| term == *word)
        }) {
            items.push(Item {
                action: Action::OpenChat(chat.id),
                title: &chat.name,
                description: if chat.group {
                    "Group conversation"
                } else {
                    "Direct conversation"
                },
                keywords: "",
            });
        }
    }
    items
}

#[derive(Default)]
struct Navigation {
    cancel: bool,
    accept: bool,
    previous: bool,
    next: bool,
}

impl Navigation {
    fn take(ctx: &Context, commands: bool) -> Self {
        ctx.input_mut(|input| Self {
            cancel: input.consume_key(Modifiers::NONE, Key::Escape),
            // In the guide, leave Enter to the focused Back/Close button.
            accept: commands && input.consume_key(Modifiers::NONE, Key::Enter),
            previous: input.consume_key(Modifiers::NONE, Key::ArrowUp)
                || input.consume_key(Modifiers::SHIFT, Key::Tab),
            next: input.consume_key(Modifiers::NONE, Key::ArrowDown)
                || input.consume_key(Modifiers::NONE, Key::Tab),
        })
    }

    fn index(&self, items: &[Item<'_>], selected: Option<Action>, edited: bool) -> Option<usize> {
        let first = (!items.is_empty()).then_some(0)?;
        if edited {
            return Some(first);
        }
        let current = items
            .iter()
            .position(|item| Some(item.action) == selected)
            .unwrap_or(first);
        Some(match (self.previous, self.next) {
            (true, false) => current.checked_sub(1).unwrap_or(items.len() - 1),
            (false, true) => (current + 1) % items.len(),
            _ => current,
        })
    }
}

fn open(ctx: &Context) -> State {
    ctx.memory_mut(|memory| {
        let previous_focus = memory.focused();
        memory.close_popup();
        memory.request_focus(query_id());
        State {
            query: String::new(),
            selected: None,
            previous_focus,
            composing: false,
            guide: None,
        }
    })
}

pub(crate) fn discard_view_session(ctx: &Context) {
    let id = state_id();
    ctx.data_mut(|data| {
        data.remove::<State>(id);
        data.remove::<Id>(id.with("handoff"));
    });
}

pub(crate) fn focus_after_layout(ctx: &Context, focus: Id) {
    ctx.data_mut(|data| data.insert_temp(state_id().with("handoff"), focus));
}

/// Egui retains the previous frame's modal layer while building widgets. Set
/// focus after those widgets have rendered, and keep that target through the
/// closing measurement pass until the underlying layer is interactive.
pub(crate) fn finish_focus(ctx: &Context) {
    let handoff = state_id().with("handoff");
    let previous_modal = ctx.memory(|memory| memory.top_modal_layer());
    let retiring = previous_modal.is_some_and(|layer| layer.id == state_id());
    let focus = ctx.data_mut(|data| {
        if retiring {
            data.get_temp::<Id>(handoff)
        } else {
            let focus = data.get_temp::<Id>(handoff);
            data.remove::<Id>(handoff);
            focus
        }
    });
    if let Some(focus) = focus {
        ctx.memory_mut(|memory| memory.request_focus(focus));
        if retiring {
            ctx.request_repaint();
        }
    }
}

fn close(ctx: &Context, state: State, action: Option<Action>) -> Option<Action> {
    if let Some(previous) = state.previous_focus.filter(|_| action.is_none()) {
        focus_after_layout(ctx, previous);
    } else {
        ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
    }
    ctx.request_discard("command palette closed");
    ctx.request_repaint();
    action
}

fn isolate_input(ctx: &Context) {
    ctx.input_mut(|input| {
        input.events.clear();
        input.raw.dropped_files.clear();
        input.raw.hovered_files.clear();
        input.raw_scroll_delta = Vec2::ZERO;
        input.smooth_scroll_delta = Vec2::ZERO;
    });
}

// A page of the existing modal, not a second window or command. Keep the
// query and virtual cursor untouched, and never execute a result on this page.
fn shortcut_guide(ui: &mut egui::Ui, p: Palette, origin: GuideOrigin, nav: &Navigation) -> bool {
    ui.heading("Keyboard shortcuts");
    ui.add_space(6.);
    let back = ui.button(match origin {
        GuideOrigin::Workspace => "Close (Esc)",
        GuideOrigin::Palette => "Back to palette (Esc)",
    });
    back.request_focus();
    ui.add_space(6.);
    egui::ScrollArea::vertical()
        .id_salt("keyboard-shortcuts")
        .max_height((ui.ctx().screen_rect().height() - 220.).clamp(80., 410.))
        .show(ui, |ui| {
            if nav.previous != nav.next {
                ui.scroll_with_delta(vec2(0., if nav.previous { 55. } else { -55. }));
            }
            let section = |ui: &mut egui::Ui, title: &str, rows: &[(&str, &str)]| {
                ui.add_space(4.);
                ui.label(RichText::new(title).strong().color(p.ink));
                ui.separator();
                for &(keys, action) in rows {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(keys).monospace().color(p.accent));
                        ui.colored_label(p.ink, action);
                    });
                }
            };
            section(
                ui,
                "Workspace",
                &[
                    ("F1", "Keyboard shortcuts"),
                    ("Ctrl+Shift+P", "Command palette"),
                    ("Ctrl+K", "Search chats"),
                    ("Ctrl+F", "Find in the open chat"),
                    ("Ctrl+Tab", "Next visible inbox chat"),
                    ("Ctrl+Shift+Tab", "Previous visible inbox chat"),
                ],
            );
            section(
                ui,
                "Inbox search and command palette",
                &[
                    ("↑ / ↓", "Move through results"),
                    ("Enter", "Open the selection"),
                    ("Esc", "Dismiss search or close the palette"),
                ],
            );
            #[cfg(target_os = "linux")]
            section(
                ui,
                "Desktop rail when New is available",
                &[("Ctrl+N", "Open the New WhatsApp chat picker")],
            );
            #[cfg(target_os = "linux")]
            section(
                ui,
                "Visible WhatsApp messages outside editors",
                &[
                    ("F6", "Focus the next message with actions"),
                    ("Shift+F6", "Focus the previous message with actions"),
                    ("Enter", "Open the focused message’s menu"),
                ],
            );
            #[cfg(target_os = "linux")]
            section(
                ui,
                "Message menu opened with F6 and Enter",
                &[("↑ / ↓", "Move through actions and reveal more when needed")],
            );
            #[cfg(target_os = "linux")]
            {
                let shortcut = |key| {
                    ui.ctx()
                        .format_shortcut(&egui::KeyboardShortcut::new(Modifiers::COMMAND, key))
                };
                let save = shortcut(Key::S);
                let review = shortcut(Key::Enter);
                section(
                    ui,
                    "Focused inline WhatsApp composer",
                    &[
                        (&save, "Save an edited draft locally"),
                        (&review, "Review the message. Confirm separately to send"),
                    ],
                );
            }
            #[cfg(target_os = "linux")]
            section(
                ui,
                "Selected WhatsApp draft text",
                &[
                    ("Ctrl+B", "Bold"),
                    ("Ctrl+I", "Italic"),
                    ("Ctrl+Shift+X", "Strikethrough"),
                    ("Ctrl+Shift+M", "Monospace"),
                ],
            );
            section(
                ui,
                "Focused sidebar divider",
                &[
                    ("← / →", "Resize the sidebar"),
                    ("Shift+← / →", "Resize in larger steps"),
                    ("Home / End", "Narrowest or widest sidebar"),
                ],
            );
        });
    ui.label(RichText::new("↑ / ↓ to scroll").size(11.).color(p.muted));
    back.clicked()
}

/// Returns only an explicit action. Cancelling restores prior keyboard focus.
/// Called before other shortcuts; modal text and input are never visible to a composer.
pub(crate) fn show(
    ctx: &Context,
    model: &Model,
    p: Palette,
    available: bool,
    can_open: impl Fn(u64) -> bool,
) -> Option<Action> {
    let id = state_id();
    let existing = ctx.data_mut(|data| data.remove_temp::<State>(id));
    if !available {
        if existing.is_some() {
            // A newer modal takes ownership of focus.
            ctx.memory_mut(|memory| memory.surrender_focus(query_id()));
            ctx.request_repaint();
        }
        return None;
    }

    let activate = ctx.input_mut(|input| input.consume_key(SHORTCUT, Key::P));
    let help = !existing
        .as_ref()
        .is_some_and(|s| s.guide.is_none() && s.composing)
        && ctx.input(|input| {
            input.focused
                && !input
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::Ime(_)))
                && input.events.iter().any(|event| {
                    matches!(event, Event::Key {
                        key: Key::F1, pressed: true, repeat: false, modifiers, ..
                    } if *modifiers == Modifiers::NONE)
                })
        });
    let from_palette = existing.is_some();
    let mut state = existing.or_else(|| (activate || help).then(|| open(ctx)))?;
    let navigation = Navigation::take(ctx, state.guide.is_none());
    if state.guide.is_some() && (navigation.cancel || help || activate) {
        return leave_guide(ctx, state, activate);
    }
    if navigation.cancel {
        isolate_input(ctx);
        return close(ctx, state, None);
    }
    if help {
        state.guide = Some(if from_palette {
            GuideOrigin::Palette
        } else {
            GuideOrigin::Workspace
        });
    }
    // An IME commit often arrives in the same frame as Enter. Never use that
    // keystroke to execute a command or let it reach the message composer.
    let ime_active = ctx.input(|input| {
        state.composing
            || input
                .events
                .iter()
                .any(|event| matches!(event, Event::Ime(_)))
    });
    ctx.input(|input| {
        for event in &input.events {
            match event {
                Event::Ime(egui::ImeEvent::Enabled | egui::ImeEvent::Preedit(_)) => {
                    state.composing = true;
                }
                Event::Ime(egui::ImeEvent::Commit(_) | egui::ImeEvent::Disabled) => {
                    state.composing = false;
                }
                _ => {}
            }
        }
    });

    let frame = egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0_f32, p.stroke))
        .corner_radius(11)
        .inner_margin(egui::Margin::same(14));
    let area = egui::Modal::default_area(id).anchor(Align2::CENTER_TOP, vec2(0., 86.));
    let mut toggle_guide = false;
    let output = egui::Modal::new(id)
        .frame(frame)
        .area(area)
        .backdrop_color(Color32::from_black_alpha(if model.dark { 128 } else { 65 }))
        .show(ctx, |ui| {
            let width = (ctx.screen_rect().width() - 48.).clamp(140., 478.);
            ui.set_width(width);
            if let Some(origin) = state.guide {
                toggle_guide = shortcut_guide(ui, p, origin, &navigation);
                return None;
            }
            let title = ui
                .horizontal(|ui| {
                    let heading = ui.label(
                        RichText::new("Command palette")
                            .size(15.)
                            .strong()
                            .color(p.ink),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(RichText::new("Esc to close").size(11.).color(p.muted));
                    });
                    heading
                })
                .inner;
            ui.add_space(8.);
            // Search is the only real focus target; results use a virtual
            // cursor so changing selection never steals text input.
            ui.memory_mut(|memory| memory.request_focus(query_id()));
            let edit = egui::Frame::new()
                .fill(p.hover)
                .stroke(Stroke::new(1.0_f32, p.accent))
                .corner_radius(8)
                .inner_margin(egui::Margin::symmetric(9, 8))
                .show(ui, |ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut state.query)
                            .id(query_id())
                            .char_limit(MAX_QUERY_CHARS)
                            .frame(false)
                            .font(FontId::proportional(14.))
                            .text_color(p.ink)
                            .hint_text(
                                RichText::new("Type a command or conversation").color(p.muted),
                            )
                            .margin(egui::Margin::ZERO)
                            .desired_width((width - 20.).max(1.)),
                    )
                    .labelled_by(title.id)
                })
                .inner;
            ui.memory_mut(|memory| {
                memory.set_focus_lock_filter(
                    query_id(),
                    egui::EventFilter {
                        tab: true,
                        vertical_arrows: true,
                        escape: true,
                        ..Default::default()
                    },
                );
            });
            let matches = matching_visible(model, &state.query, &can_open);
            let index = navigation.index(&matches, state.selected, edit.changed());
            state.selected = index.map(|index| matches[index].action);
            ui.add_space(7.);
            if matches.is_empty() {
                ui.label(
                    RichText::new("No matching commands or conversations")
                        .size(13.)
                        .color(p.muted),
                );
                ui.add_space(5.);
            }
            let mut pointer = None;
            for (row, item) in matches.iter().enumerate() {
                if draw_row(ui, item, Some(row) == index, p) {
                    pointer = Some(item.action);
                }
            }
            ui.add_space(7.);
            ui.separator();
            ui.horizontal_wrapped(|ui| {
                toggle_guide = ui
                    .add_enabled(!ime_active, egui::Button::new("Shortcuts (F1)"))
                    .clicked();
                ui.label(
                    RichText::new("Arrow keys to navigate     Enter to run")
                        .size(11.)
                        .color(p.muted),
                );
            });
            pointer
        });

    // Egui modality gates pointer widgets by layer. Keyboard events are
    // removed only AFTER the palette has handled text and clipboard input, so
    // hand-off on an accepting or cancelling frame still cannot send a draft.
    isolate_input(ctx);
    if output.backdrop_response.clicked() {
        close(ctx, state, None)
    } else if toggle_guide && state.guide.is_some() {
        leave_guide(ctx, state, false)
    } else if toggle_guide || state.guide.is_some() {
        if toggle_guide {
            state.guide = Some(GuideOrigin::Palette);
            ctx.request_discard("show keyboard shortcuts");
            ctx.request_repaint();
        }
        ctx.data_mut(|data| data.insert_temp(id, state));
        None
    } else if let Some(action) = output.inner.or_else(|| {
        (navigation.accept && !ime_active)
            .then_some(state.selected)
            .flatten()
    }) {
        close(ctx, state, Some(action))
    } else {
        ctx.data_mut(|data| data.insert_temp(id, state));
        None
    }
}

fn leave_guide(ctx: &Context, mut state: State, open_palette: bool) -> Option<Action> {
    isolate_input(ctx);
    if open_palette || matches!(state.guide, Some(GuideOrigin::Palette)) {
        state.guide = None;
        state.composing = false;
        ctx.request_discard("return to command palette");
        ctx.data_mut(|data| data.insert_temp(state_id(), state));
        ctx.request_repaint();
        None
    } else {
        close(ctx, state, None)
    }
}

fn draw_row(ui: &mut egui::Ui, item: &Item<'_>, selected: bool, p: Palette) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 35.), Sense::click());
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::SelectableLabel, true, selected, item.title)
    });
    let response = response.on_hover_cursor(egui::CursorIcon::PointingHand);
    if selected || response.hovered() {
        ui.painter()
            .rect_filled(rect, 8, if selected { p.tint } else { p.hover });
    }

    let center = rect.left_center() + vec2(16., 0.);
    let icon = match item.action {
        Action::OpenChat(_) => "chats",
        Action::FocusGlobalSearch | Action::FocusActiveSearch => "search",
    };
    let texture = icon_texture(ui.ctx(), icon);
    ui.painter().image(
        texture.id(),
        Rect::from_center_size(center, vec2(17., 17.)),
        Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
        if selected { p.accent } else { p.muted },
    );

    let x = rect.left() + 31.;
    one_line(
        ui,
        Rect::from_min_size(
            egui::pos2(x, rect.top() + 2.),
            Vec2::new(rect.right() - x - 6., 17.),
        ),
        item.title,
        13.5,
        p.ink,
    );
    one_line(
        ui,
        Rect::from_min_size(
            egui::pos2(x, rect.top() + 18.),
            Vec2::new(rect.right() - x - 6., 15.),
        ),
        item.description,
        10.5,
        p.muted,
    );
    response.clicked()
}

fn icon_texture(ctx: &Context, name: &'static str) -> egui::TextureHandle {
    let id = state_id().with(name);
    if let Some(texture) = ctx.data(|data| data.get_temp::<egui::TextureHandle>(id)) {
        return texture;
    }
    let bytes = match name {
        "chats" => include_bytes!("../assets/ui/icons/messages-square.rgba"),
        _ => include_bytes!("../assets/ui/icons/search.rgba"),
    };
    let texture = ctx.load_texture(
        name,
        egui::ColorImage::from_rgba_unmultiplied([48, 48], bytes),
        egui::TextureOptions::LINEAR,
    );
    ctx.data_mut(|data| data.insert_temp(id, texture.clone()));
    texture
}

fn one_line(ui: &egui::Ui, rect: Rect, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple(
        text.to_owned(),
        FontId::proportional(size),
        color,
        rect.width().max(1.),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    ui.painter()
        .galley(rect.min, ui.painter().layout_job(job), color);
}

#[cfg(test)]
mod tests;
