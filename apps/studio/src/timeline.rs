//! The active conversation. Identity, search and scroll position belong to
//! this pane; message mutations go through the local model.
mod linked_focus;
mod message_dialog;

use crate::shell::{Palette, avatar, palette};
use crate::{
    durable_text::{
        message_stars::{StarIntent, StarMenu},
        reading_position::{ViewChange, ViewPlan, visible_checkpoint},
    },
    model::{Chat, Message, Model},
};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Id, Key, Modifiers, Pos2, Rect, Response,
    Sense, Stroke, StrokeKind, Ui, pos2, vec2,
};

/// The search cursor stores the actual message id, not a row offset. Appending
/// a new match shouldn't move someone who's reading an older result.
#[derive(Clone, Default)]
struct Find {
    query: String,
    hit: Option<u64>,
}

fn find_id(ctx: &egui::Context, chat: u64) -> Id {
    Id::new(("find-in-chat", crate::shell::view_session_id(ctx), chat))
}

fn matches(chat: &Chat, query: &str) -> Vec<u64> {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    chat.messages
        .iter()
        .rev()
        .filter(|m| m.text.to_lowercase().contains(&needle))
        .map(|m| m.id)
        .collect()
}

fn control(ui: &Ui, center: Pos2, label: &str, p: &Palette) -> Response {
    let area = Rect::from_center_size(center, vec2(32., 32.));
    let response = ui.interact(area, ui.make_persistent_id(label), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    if response.hovered() || response.has_focus() {
        ui.painter().circle_filled(center, 16., p.hover);
    }
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(label)
}

fn caption(ui: &Ui, pos: Pos2, width: f32, text: &str, size: f32, color: Color32) {
    let mut job = egui::text::LayoutJob::simple(
        text.replace(['\r', '\n'], " "),
        FontId::proportional(size),
        color,
        width.max(1.),
    );
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let line = ui.painter().layout_job(job);
    ui.painter().galley(pos, line, color);
}

fn menu_row(ui: &mut Ui, label: &str, p: &Palette) -> bool {
    menu_response(ui, label, p).clicked()
}

fn menu_response(ui: &mut Ui, label: &str, p: &Palette) -> egui::Response {
    menu_button(ui, label, p, None)
}

fn menu_button(ui: &mut Ui, label: &str, p: &Palette, stable: Option<Id>) -> egui::Response {
    let size = vec2(ui.available_width(), 32.);
    let (rect, response) = if let Some(id) = stable {
        let (_, rect) = ui.allocate_space(size);
        let sense = if ui.is_rect_visible(rect) && ui.clip_rect().contains_rect(rect) {
            Sense::click()
        } else {
            // A clipped keyboard row is only a reveal target, not an
            // actionable or tabbable control until it is fully in view.
            Sense::hover()
        };
        (rect, ui.interact(rect, id, sense))
    } else {
        ui.allocate_exact_size(size, Sense::click())
    };
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
    let active = response.hovered() || response.has_focus();
    if active {
        ui.painter().rect_filled(rect, 8, p.tint);
    }
    caption(
        ui,
        rect.min + vec2(10., 8.),
        rect.width() - 20.,
        label,
        14.,
        if active { p.accent } else { p.ink },
    );
    response
}

pub fn dialog_open(ctx: &egui::Context) -> bool {
    message_dialog::is_open(ctx)
}

pub(crate) fn discard_view_session(ctx: &egui::Context) {
    message_dialog::discard_view_session(ctx);
}

pub(crate) fn find_open(ctx: &egui::Context, chat: u64) -> bool {
    let id = find_id(ctx, chat);
    ctx.data(|data| data.get_temp::<Find>(id).is_some())
}

pub(crate) fn find_owns_keyboard(ctx: &egui::Context, chat: u64) -> bool {
    let id = find_id(ctx, chat).with("query");
    find_open(ctx, chat)
        && ctx.memory(|memory| {
            memory.has_focus(id) || (memory.focused().is_none() && memory.had_focus_last_frame(id))
        })
}

/// Cancel an asynchronous restore before a pointer/wheel interaction with
/// this pane. Recording below is stricter: the ScrollArea must consume it.
pub(crate) fn reading_interaction(ctx: &egui::Context, rect: Rect) -> bool {
    ctx.input(|input| {
        input
            .pointer
            .hover_pos()
            .is_some_and(|point| rect.contains(point))
            && (input.smooth_scroll_delta.y.abs() > 0.0 || input.pointer.any_down())
    })
}

pub(crate) fn focus_search(ctx: &egui::Context, chat: u64) {
    let id = find_id(ctx, chat);
    #[cfg(target_os = "linux")]
    {
        let selection = crate::shell::selection_generation(ctx);
        ctx.data_mut(|data| data.insert_temp(id.with("explicit-linked"), selection));
    }
    ctx.data_mut(|data| {
        if data.get_temp::<Find>(id).is_none() {
            data.insert_temp(id, Find::default());
        }
    });
    crate::command_palette::focus_after_layout(ctx, id.with("query"));
    ctx.request_repaint();
}

pub fn header(
    ui: &mut Ui,
    model: &mut Model,
    mut durable: Option<&mut crate::durable_text::DurableText>,
    input_owned: bool,
    ordinary_visible: bool,
    activity: Option<&str>,
    observed_timer: Option<&str>,
) {
    let p = palette(model.dark);
    let area = ui.available_rect_before_wrap();
    let Some(chat) = model.chats.iter().find(|c| c.id == model.active) else {
        return;
    };
    let id = find_id(ui.ctx(), chat.id);
    if input_owned {
        ui.disable();
        if let Some(find) = ui.data(|data| data.get_temp::<Find>(id)) {
            caption(
                ui,
                pos2(area.left() + 16., area.center().y - 8.),
                area.width() - 32.,
                &find.query,
                14.,
                p.muted,
            );
            return;
        }
    }
    let open = !input_owned
        && !dialog_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F));
    let state = ui.data_mut(|d| d.remove_temp::<Find>(id));
    #[cfg(target_os = "linux")]
    let use_linked_find = ordinary_visible
        && durable
            .as_deref()
            .is_some_and(|store| store.linked_find_available(ui.ctx(), model));
    #[cfg(target_os = "linux")]
    {
        if let Some(request) = ui.data_mut(|d| d.remove_temp::<u64>(id.with("explicit-linked")))
            && request == crate::shell::selection_generation(ui.ctx())
            && !input_owned
            && use_linked_find
            && let Some(store) = durable.as_deref_mut()
        {
            store.begin_linked_find(ui.ctx(), model);
            return;
        }
        if open
            && use_linked_find
            && let Some(store) = durable.as_deref_mut()
        {
            store.begin_linked_find(ui.ctx(), model);
            return;
        }
    }
    if open || state.is_some() {
        let mut find = state.unwrap_or_default();
        if !find_bar(ui, model, &p, area, &mut find, open) {
            ui.data_mut(|d| d.insert_temp(id, find));
        }
        return;
    }

    let pad = if area.width() < 440. { 12. } else { 24. };
    let y = area.center().y;
    let face = pos2(area.left() + pad + 20., y);
    let more = pos2(area.right() - pad - 16., y);
    let lens = more - vec2(38., 0.);
    avatar(ui.painter(), face, 20., chat, model.dark);
    let x = face.x + 32.;
    let max = lens.x - x - 20.;
    caption(ui, pos2(x, y - 19.), max, &chat.name, 16., p.ink);
    let (subtitle, color) = activity.map_or(
        (observed_timer.unwrap_or(chat.about.as_str()), p.muted),
        |note| (note, p.accent),
    );
    let subtitle_pos = pos2(x, y + 3.);
    caption(ui, subtitle_pos, max, subtitle, 13., color);
    if activity.is_none() && observed_timer.is_some() && !input_owned && max > 0. {
        let _ = ui.interact(
            Rect::from_min_size(subtitle_pos, vec2(max, 17.)),
            id.with("observed-direct-timer"),
            Sense::hover(),
        ).on_hover_text(format!(
            "{subtitle}\nLast timer setting received from this contact during this connection. Not a check of the current setting, a message deadline or a read receipt. Wasabi doesn’t show disappearing messages.",
        ));
    }
    let search = control(ui, lens, "Find in this chat (Ctrl+F)", &p);
    let pen = Stroke::new(1.7_f32, p.ink);
    ui.painter().circle_stroke(lens - vec2(2., 2.), 6., pen);
    ui.painter()
        .line_segment([lens + vec2(2.5, 2.5), lens + vec2(7., 7.)], pen);
    if search.clicked() {
        #[cfg(target_os = "linux")]
        if use_linked_find && let Some(store) = durable.as_deref_mut() {
            store.begin_linked_find(ui.ctx(), model);
            return;
        }
        ui.data_mut(|d| d.insert_temp(id, Find::default()));
        ui.memory_mut(|m| m.request_focus(id.with("query")));
        ui.ctx().request_repaint();
    }
    if durable
        .as_deref()
        .is_some_and(|store| store.linked_date_open(chat.id))
    {
        return; // This context is for reading; chat preferences remain on the normal pane.
    }
    let options = control(
        ui,
        more,
        if durable.is_some() {
            "Chat preferences"
        } else {
            "Chat options"
        },
        &p,
    );
    for dx in [-6., 0., 6.] {
        ui.painter().circle_filled(more + vec2(dx, 0.), 1.8, p.ink);
    }
    if let Some(durable) = &mut durable {
        durable.chat_preferences_menu(ui, model, &options, ordinary_visible);
        return;
    }
    let popup = options.id.with(chat.id);
    if options.clicked() {
        ui.memory_mut(|m| m.toggle_popup(popup));
    }
    egui::popup_below_widget(
        ui,
        popup,
        &options,
        egui::PopupCloseBehavior::CloseOnClick,
        |ui| {
            ui.set_width(216.);
            let chat = model.selected_mut();
            if menu_row(
                ui,
                if chat.pinned {
                    "Unpin chat"
                } else {
                    "Pin chat"
                },
                &p,
            ) {
                chat.pinned = !chat.pinned;
            }
            if menu_row(
                ui,
                if chat.muted {
                    "Unmute chat"
                } else {
                    "Mute chat"
                },
                &p,
            ) {
                chat.muted = !chat.muted;
            }
            ui.separator();
            ui.weak("Starred in this chat");
            if !chat.messages.iter().any(|m| m.starred) {
                ui.small("No starred messages");
            }
            let jump = egui::ScrollArea::vertical()
                .max_height(180.)
                .show(ui, |ui| {
                    let mut target = None;
                    for message in chat.messages.iter().rev().filter(|m| m.starred) {
                        if menu_row(ui, &message.text, &p) {
                            target = Some(message.id);
                        }
                    }
                    target
                })
                .inner;
            if jump.is_some() {
                model.jump_to = jump;
            }
        },
    );
}

fn find_bar(
    ui: &mut Ui,
    model: &mut Model,
    p: &Palette,
    area: Rect,
    state: &mut Find,
    focus: bool,
) -> bool {
    let center = area.center().y;
    let close = pos2(area.right() - 24., center);
    let next = close - vec2(33., 0.);
    let prev = next - vec2(33., 0.);
    let input = Rect::from_min_max(
        pos2(area.left() + 12., center - 19.),
        pos2(prev.x - 80., center + 19.),
    );
    let id = find_id(ui.ctx(), model.active).with("query");
    let focused = focus || ui.memory(|mem| mem.has_focus(id));
    let border = if focused { p.accent } else { p.stroke };
    ui.painter()
        .rect(input, 11, p.hover, (1., border), StrokeKind::Inside);
    let response = ui.put(
        input,
        egui::TextEdit::singleline(&mut state.query)
            .id(id)
            .frame(false)
            .text_color(p.ink)
            .hint_text(egui::RichText::new("Find in chat").color(p.muted))
            .desired_width(input.width())
            .margin(egui::Margin::symmetric(11, 10)),
    );
    if focus {
        response.request_focus();
    }
    let pen = Stroke::new(1.7_f32, p.ink);
    let hits = matches(model.selected(), &state.query);
    let mut step = 0;
    for (position, dir, label) in [(prev, 1, "Older match"), (next, -1, "Newer match")] {
        let color = if hits.len() > 1 { p.ink } else { p.stroke };
        let dy = dir as f32 * 3.;
        if hits.len() > 1 && control(ui, position, label, p).clicked() {
            step = dir;
        }
        ui.painter().add(egui::Shape::line(
            vec![
                position + vec2(-5., dy),
                position - vec2(0., dy),
                position + vec2(5., dy),
            ],
            (1.7, color),
        ));
    }
    if !dialog_open(ui.ctx())
        && !ui.memory(|memory| memory.any_popup_open())
        && response.lost_focus()
        && ui.input(|i| i.key_pressed(Key::Enter))
    {
        step = ui.input(|i| if i.modifiers.shift { -1 } else { 1 });
        response.request_focus();
    }
    let old = hits.iter().position(|id| Some(*id) == state.hit);
    let index = if hits.is_empty() || response.changed() {
        0
    } else {
        (old.unwrap_or(0) as isize + step).rem_euclid(hits.len() as isize) as usize
    };
    state.hit = hits.get(index).copied();
    if (response.changed() || step != 0) && state.hit.is_some() {
        model.jump_to = state.hit;
    }
    let count = if hits.is_empty() {
        "0 / 0".into()
    } else {
        format!("{} / {}", index + 1, hits.len())
    };
    ui.painter().text(
        prev - vec2(46., 0.),
        Align2::CENTER_CENTER,
        count,
        FontId::proportional(12.),
        p.muted,
    );
    let exit = control(ui, close, "Close search (Esc)", p);
    for dy in [-5., 5.] {
        ui.painter()
            .line_segment([close - vec2(5., dy), close + vec2(5., dy)], pen);
    }
    if exit.clicked()
        || (!ui.memory(|mem| mem.any_popup_open())
            && !dialog_open(ui.ctx())
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)))
    {
        response.surrender_focus();
        ui.ctx().request_repaint();
        return true;
    }
    false
}

fn grouped(a: &Message, b: &Message) -> bool {
    fn minutes(time: &str) -> Option<u16> {
        let (h, m) = time.split_once(':')?;
        let (h, m) = (h.parse::<u16>().ok()?, m.parse::<u16>().ok()?);
        if h < 24 && m < 60 {
            Some(h * 60 + m)
        } else {
            None
        }
    }

    a.mine == b.mine
        && a.author == b.author
        && a.day == b.day
        && (a.time == b.time
            || matches!((minutes(&a.time), minutes(&b.time)),
            (Some(first), Some(second)) if (first..=first + 5).contains(&second)))
}

fn day_marker(ui: &mut Ui, day: &str, p: &Palette) {
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), 52.), Sense::hover());
    if !ui.is_rect_visible(slot) {
        return;
    }
    let text = ui
        .painter()
        .layout_no_wrap(day.into(), FontId::proportional(12.), p.muted);
    let pill = Rect::from_center_size(slot.center(), text.size() + vec2(24., 10.));
    ui.painter()
        .rect(pill, 13, p.surface, (1., p.stroke), StrokeKind::Inside);
    ui.painter()
        .galley(pill.center() - text.size() * 0.5, text, p.muted);
}

use crate::durable_text::{
    forward_batch, local_reactions, message_info, workspace_message_pin::PinVisit,
    workspace_pin_set,
};

const PAD: f32 = 13.;
const QUOTE: f32 = 47.;
const NAME: f32 = 19.;
const IMAGE_LINE: f32 = 33.;
const LOCATION_LINE: f32 = 33.;
const POLL_ACTION_LINE: f32 = 33.;
const FORWARD_LINE: f32 = 17.;
const MENTION_LINE: f32 = 17.;
const REACTION_LINE: f32 = 21.;

struct Row<'a> {
    message: &'a Message,
    quote: Option<&'a Message>,
    show_name: bool,
    mentioned_you: bool,
    image: bool,
    linked_location: bool,
    view_location: bool,
    vote_poll: bool,
    forwarded: bool,
    corners: CornerRadius,
    body: std::sync::Arc<egui::Galley>,
    meta: std::sync::Arc<egui::Galley>,
    reactions: Option<std::sync::Arc<egui::Galley>>,
    size: egui::Vec2,
}

fn message_body(
    ui: &Ui,
    message: &Message,
    max_width: f32,
    p: &Palette,
    linked_text: bool,
) -> std::sync::Arc<egui::Galley> {
    #[cfg(target_os = "linux")]
    if let Some(poll) = message
        .linked_poll
        .as_ref()
        .filter(|_| message.is_linked_poll())
    {
        let mut job = egui::text::LayoutJob::default();
        job.wrap.max_width = max_width;
        let format = |size, color| egui::TextFormat {
            font_id: FontId::proportional(size),
            color,
            ..Default::default()
        };
        job.append("WhatsApp poll\n", 0., format(12., p.accent));
        job.append(&poll.question, 0., format(17., p.ink));
        for (index, option) in poll.options.iter().enumerate() {
            job.append(
                &format!("\n{}. {option}", index + 1),
                0.,
                format(15., p.ink),
            );
        }
        let note = if poll.selectable == 1 {
            "\nOne choice · Results not shown here".into()
        } else {
            format!(
                "\nUp to {} choices · Results not shown here",
                poll.selectable
            )
        };
        job.append(&note, 0., format(12., p.muted));
        return ui.painter().layout_job(job);
    }
    if linked_text
        && let Some(job) = crate::linked_format::layout(ui, &message.text, max_width, p.ink)
    {
        return ui.painter().layout_job(job);
    }
    ui.painter().layout(
        message.text.clone(),
        FontId::proportional(15.),
        p.ink,
        max_width,
    )
}

struct RowDecor<'a> {
    status: Option<&'a str>,
    linked_text: bool,
    mentioned_you: bool,
    image: bool,
    linked_location: bool,
    view_location: bool,
    vote_poll: bool,
    starred: bool,
    forwarded: bool,
    local_edit: bool,
    separate_author: bool,
}

impl<'a> Row<'a> {
    fn measure(
        ui: &Ui,
        chat: &'a Chat,
        index: usize,
        max_width: f32,
        p: &Palette,
        decor: RowDecor<'_>,
    ) -> Self {
        let RowDecor {
            status,
            linked_text,
            mentioned_you,
            image,
            linked_location,
            view_location,
            vote_poll,
            starred,
            forwarded,
            local_edit,
            separate_author,
        } = decor;
        let m = &chat.messages[index];
        let linked = !separate_author && index > 0 && grouped(&chat.messages[index - 1], m);
        let next = !separate_author
            && chat
                .messages
                .get(index + 1)
                .is_some_and(|next| grouped(m, next));
        let show_name = !m.mine && chat.group && !linked;
        let mut corners = CornerRadius::same(15);
        let top = if linked { 4 } else { 15 };
        let bottom = if next { 4 } else { 15 };
        if m.mine {
            corners.ne = top;
            corners.se = bottom;
        } else {
            corners.nw = top;
            corners.sw = bottom;
        }
        let quote = m
            .reply_to
            .and_then(|id| chat.messages.iter().find(|row| row.id == id));
        let body = if view_location {
            ui.painter().layout(
                "Shared location".into(),
                FontId::proportional(15.),
                p.ink,
                max_width,
            )
        } else {
            message_body(ui, m, max_width, p, linked_text)
        };
        let reactions = linked_reaction_summary(m).map(|text| {
            ui.painter()
                .layout(text, FontId::proportional(13.), p.ink, max_width)
        });
        let star = if starred { "★  " } else { "" };
        let stamp = if let Some(status) = status {
            let edit = if local_edit { "Edited locally · " } else { "" };
            format!("{star}{edit}{} · {status}", m.time)
        } else {
            format!(
                "{star}{}{}",
                if m.edited { "Edited · " } else { "" },
                m.time
            )
        };
        let meta = ui
            .painter()
            .layout_no_wrap(stamp, FontId::proportional(11.5), p.muted);
        // Reserve the timestamp only on the final line. A full last line
        // moves the timestamp below the body without narrowing every row.
        let last = body.rows.last().map_or(0., |r| r.rect.width());
        let inline = last + 14. + meta.size().x;
        let mut width = body.size().x;
        let mut height = body.size().y + 18.;
        if inline <= max_width {
            width = width.max(inline);
        } else {
            height += meta.size().y + 2.;
        }
        if show_name {
            height += NAME;
            width = width.max(90.);
        }
        if quote.is_some() || m.linked_quote.is_some() {
            height += QUOTE;
            width = width.max(248.);
        }
        if image {
            height += IMAGE_LINE;
            width = width.max(155.);
        }
        if view_location {
            height += LOCATION_LINE;
            width = width.max(180.);
        }
        if vote_poll {
            height += POLL_ACTION_LINE;
            width = width.max(168.);
        }
        if mentioned_you {
            height += MENTION_LINE;
            width = width.max(96.);
        }
        if forwarded {
            height += FORWARD_LINE;
            width = width.max(112.);
        }
        if let Some(display) = &reactions {
            height += display.size().y.max(REACTION_LINE);
            if inline <= max_width {
                height += meta.size().y + 2.;
            }
            width = width.max(display.size().x);
        }
        let size = vec2(width.min(max_width) + PAD * 2., height);
        Self {
            message: m,
            quote,
            show_name,
            mentioned_you,
            image,
            linked_location,
            view_location,
            vote_poll,
            forwarded,
            corners,
            body,
            meta,
            reactions,
            size,
        }
    }

    fn draw(
        &self,
        ui: &mut Ui,
        p: &Palette,
        bubble: Rect,
        highlighted: bool,
        menu: ActionMenu<'_>,
        keyboard: &mut linked_focus::Rows,
    ) -> Option<Action> {
        let m = self.message;
        let paint = ui.painter();
        let fill = if m.mine { p.tint } else { p.surface };
        paint.rect_filled(bubble.translate(vec2(0., 1.)), self.corners, p.stroke);
        paint.rect_filled(bubble, self.corners, fill);
        if highlighted {
            paint.rect_stroke(bubble, self.corners, (1.8, p.accent), StrokeKind::Outside);
        }
        let mut pos = bubble.min + vec2(PAD, 8.);
        let width = bubble.width() - 2. * PAD;
        if self.show_name {
            caption(ui, pos, width, &m.author, 13., p.accent);
            pos.y += NAME;
        }
        if self.mentioned_you {
            caption(ui, pos, width, "Mentioned you", 12., p.accent);
            pos.y += MENTION_LINE;
        }
        if self.forwarded {
            caption(ui, pos, width, "Forwarded locally", 12., p.muted);
            pos.y += FORWARD_LINE;
        }
        // Register the general message target first, so quote and preview
        // controls receive clicks within their own smaller, topmost hit areas.
        let mut action = if m.is_linked_poll() || self.linked_location {
            None
        } else {
            actions(ui, p, bubble, m, menu, keyboard)
        };
        let quote = self
            .quote
            .map(|q| (q.id, q.author.as_str(), q.text.as_str()))
            .or_else(|| {
                Some((
                    m.reply_to?,
                    "Quoted saved message",
                    m.linked_quote.as_deref()?,
                ))
            });
        let quoted = quote.map(|(id, author, text)| {
            let rect = Rect::from_min_size(pos, vec2(width, QUOTE - 6.));
            paint.rect_filled(rect, 7, p.accent.gamma_multiply(0.08));
            paint.rect_filled(
                Rect::from_min_size(pos, vec2(3., rect.height())),
                2,
                p.accent,
            );
            caption(ui, pos + vec2(10., 4.), width - 18., author, 12., p.accent);
            caption(ui, pos + vec2(10., 20.), width - 18., text, 13., p.ink);
            pos.y += QUOTE;
            (rect, id)
        });
        let view_png = if self.image {
            let area = Rect::from_min_size(pos, vec2(width, IMAGE_LINE - 4.));
            let button = ui
                .interact(
                    area,
                    ui.make_persistent_id(("view-local-png", m.id)),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            button.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "View PNG preview")
            });
            paint.rect_filled(
                area,
                8,
                if button.hovered() || button.has_focus() {
                    p.hover
                } else {
                    p.surface
                },
            );
            caption(
                ui,
                pos + vec2(9., 6.),
                width - 18.,
                "View PNG preview",
                13.,
                p.accent,
            );
            pos.y += IMAGE_LINE;
            button.clicked()
        } else {
            false
        };
        if self.view_location {
            let area = Rect::from_min_size(pos, vec2(width, LOCATION_LINE - 4.));
            let text = "View saved coordinates";
            let visible = ui.clip_rect().contains_rect(area);
            let button = ui
                .interact(
                    area,
                    ui.make_persistent_id((
                        "saved-whatsapp-location",
                        crate::shell::view_session_id(ui.ctx()),
                        m.id,
                    )),
                    if visible {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            button
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, visible, text));
            paint.rect_filled(
                area,
                8,
                if button.hovered() || button.has_focus() {
                    p.hover
                } else {
                    p.surface
                },
            );
            caption(ui, pos + vec2(9., 6.), width - 18., text, 13., p.accent);
            pos.y += LOCATION_LINE;
            if visible && local_reactions::menu_activated(ui, button) {
                action = Some(Action::LinkedLocation(m.id));
            }
        }
        if self.vote_poll {
            let area = Rect::from_min_size(pos, vec2(width, POLL_ACTION_LINE - 4.));
            let text = "Vote on WhatsApp…";
            let visible = ui.clip_rect().contains_rect(area);
            let button = ui
                .interact(
                    area,
                    ui.make_persistent_id((
                        "vote-whatsapp-poll",
                        crate::shell::view_session_id(ui.ctx()),
                        m.id,
                    )),
                    if visible {
                        Sense::click()
                    } else {
                        Sense::hover()
                    },
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            button
                .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, visible, text));
            paint.rect_filled(
                area,
                8,
                if button.hovered() || button.has_focus() {
                    p.hover
                } else {
                    p.surface
                },
            );
            caption(ui, pos + vec2(9., 6.), width - 18., text, 13., p.accent);
            pos.y += POLL_ACTION_LINE;
            if visible && local_reactions::menu_activated(ui, button) {
                action = Some(Action::LinkedPollVote(m.id));
            }
        }
        paint.galley(pos, self.body.clone(), p.ink);
        if let Some(display) = &self.reactions {
            let line = pos + vec2(0., self.body.size().y + 3.);
            let rect = Rect::from_min_size(line, display.size());
            paint.galley(line, display.clone(), p.ink);
            ui.interact(
                rect,
                ui.make_persistent_id(("linked-reactions", m.id)),
                Sense::hover(),
            )
            .on_hover_text("Observed WhatsApp reactions");
        }
        paint.galley(
            bubble.max - vec2(PAD, 7.) - self.meta.size(),
            self.meta.clone(),
            p.muted,
        );

        if view_png {
            action = Some(Action::ImagePreview(m.id));
        }
        if let Some((rect, id)) = quoted {
            if let ActionMenu::Durable(menu) = menu
                && menu.linked_chat
            {
                // Both a loaded quote and an older quote use the same
                // exact source+target command, never a bare local ID jump.
                if menu.linked_quote_jump && ui.clip_rect().contains_rect(rect) {
                    let label = "Jump to quoted message";
                    let response = ui
                        .interact(
                            rect,
                            ui.make_persistent_id((
                                "linked-quote",
                                crate::shell::view_session_id(ui.ctx()),
                                m.id,
                            )),
                            Sense::click(),
                        )
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(label);
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                    });
                    if local_reactions::menu_activated(ui, response) {
                        action = Some(Action::LinkedQuoteJump(m.id, id));
                    }
                }
            } else if ui
                .interact(rect, ui.make_persistent_id(("quote", m.id)), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Jump to message")
                .clicked()
            {
                action = Some(Action::Jump(id));
            }
        }
        if let ActionMenu::Durable(&DurableActionMenu {
            reaction_badge: Some(reaction),
            ..
        }) = menu
        {
            // Use the non-message side gutter; never replace a delivery
            // chip, existing badge interaction or the reading row height.
            let x = if m.mine {
                bubble.left() - 15.
            } else {
                bubble.right() + 15.
            };
            let badge = Rect::from_center_size(pos2(x, bubble.bottom() - 11.), vec2(26., 19.));
            local_reactions::draw_badge(ui, badge, m.id, reaction);
        }
        if matches!(menu, ActionMenu::Sample)
            && let Some(reaction) = &m.reaction
        {
            let x = if m.mine {
                bubble.right() - 24.
            } else {
                bubble.left() + 24.
            };
            let badge = Rect::from_center_size(pos2(x, bubble.bottom() + 4.), vec2(31., 23.));
            let response = ui
                .interact(
                    badge,
                    ui.make_persistent_id(("badge", m.id)),
                    Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Remove reaction");
            ui.painter()
                .rect(badge, 12, p.surface, (1., p.stroke), StrokeKind::Inside);
            ui.painter().text(
                badge.center(),
                Align2::CENTER_CENTER,
                reaction.trim_end_matches('\u{fe0f}'),
                FontId::proportional(15.),
                reaction_color(reaction, p),
            );
            if response.clicked() {
                action = Some(Action::React(m.id, ""));
            }
        }
        action
    }
}

#[derive(Clone, Copy)]
enum ActionMenu<'a> {
    Sample,
    Durable(&'a DurableActionMenu),
}

// Borrow typed popup scopes from the visible row's stack record. Only the
// exact copied popup target outlives this draw, without a per-row allocation.
struct DurableActionMenu {
    linked_menu_owner: Option<Id>,
    reply: bool,
    local_copy: bool,
    linked_own_copy: bool,
    forward: bool,
    queued_text_actions: bool,
    reaction_target: Option<local_reactions::Target>,
    workspace_pin_target: Option<workspace_pin_set::Target>,
    message_info_target: Option<message_info::Target>,
    forward_batch_target: Option<forward_batch::Target>,
    linked_chat: bool,
    own_device_history: bool,
    linked_quote_jump: bool,
    linked_preview: bool,
    linked_download: bool,
    linked_reply: bool,
    linked_star: bool,
    linked_react: bool,
    linked_pin: bool,
    linked_group_sender: bool,
    linked_reaction_details: bool,
    linked_read_receipt: bool,
    linked_delete_for_me: bool,
    linked_own: (bool, bool),
    linked_own_forward: bool,
    linked_group_receipts: bool,
    reaction_badge: Option<wasabi_backend::message_reactions::LocalReaction>,
    chat: u64,
    selection: u64,
    star: Option<StarMenu>,
    notice: Option<&'static str>,
}

#[derive(Clone, Copy)]
struct DurableMessageMenu {
    chat: u64,
    selection: u64,
    popup: Id,
    reaction_target: Option<local_reactions::Target>,
    workspace_pin_target: Option<workspace_pin_set::Target>,
    message_info_target: Option<message_info::Target>,
    forward_batch_target: Option<forward_batch::Target>,
    linked_download: Option<u64>,
    linked_preview: Option<u64>,
    linked_reply: Option<u64>,
    linked_star: Option<u64>,
    linked_react: Option<u64>,
    linked_pin: Option<u64>,
    linked_group_sender: Option<u64>,
    linked_reaction_details: Option<u64>,
    linked_read_receipt: Option<u64>,
    linked_delete_for_me: Option<u64>,
    linked_own: Option<(u64, (bool, bool))>,
    linked_own_forward: Option<u64>,
    linked_own_copy: Option<u64>,
    linked_group_receipts: Option<u64>,
}

impl DurableActionMenu {
    // Pointer and keyboard share one exact scope; only an explicit open
    // stores it. No action is authorized by focus or by row position.
    fn snapshot(&self, row: u64, popup: Id) -> DurableMessageMenu {
        DurableMessageMenu {
            chat: self.chat,
            selection: self.selection,
            popup,
            reaction_target: self.reaction_target,
            workspace_pin_target: self.workspace_pin_target,
            message_info_target: self.message_info_target,
            forward_batch_target: self.forward_batch_target,
            linked_download: self.linked_download.then_some(row),
            linked_preview: self.linked_preview.then_some(row),
            linked_reply: self.linked_reply.then_some(row),
            linked_star: self.linked_star.then_some(row),
            linked_react: self.linked_react.then_some(row),
            linked_pin: self.linked_pin.then_some(row),
            linked_group_sender: self.linked_group_sender.then_some(row),
            linked_reaction_details: self.linked_reaction_details.then_some(row),
            linked_read_receipt: self.linked_read_receipt.then_some(row),
            linked_delete_for_me: self.linked_delete_for_me.then_some(row),
            linked_own: (self.linked_own != (false, false)).then_some((row, self.linked_own)),
            linked_own_forward: self.linked_own_forward.then_some(row),
            linked_own_copy: self.linked_own_copy.then_some(row),
            linked_group_receipts: self.linked_group_receipts.then_some(row),
        }
    }
}

fn message_menu_id(ctx: &egui::Context) -> Id {
    Id::new((
        "durable-message-menu",
        crate::shell::view_session_id(ctx),
        ctx.viewport_id(),
    ))
}

pub(crate) fn durable_message_menu_open(ctx: &egui::Context, chat: u64, selection: u64) -> bool {
    durable_message_popup(ctx, chat, selection).is_some()
}

fn durable_message_popup(ctx: &egui::Context, chat: u64, selection: u64) -> Option<Id> {
    let id = message_menu_id(ctx);
    ctx.data(|data| data.get_temp::<DurableMessageMenu>(id))
        .filter(|state| {
            state.chat == chat
                && state.selection == selection
                && ctx.memory(|memory| memory.is_popup_open(state.popup))
        })
        .map(|state| state.popup)
}

#[derive(Clone, Copy)]
pub(crate) enum DurableMessageIntent {
    Star(StarIntent),
    Forward(u64),
    QueuedEdit(u64),
    QueuedCancel(u64),
    LocalReaction(local_reactions::Target),
    WorkspacePin(workspace_pin_set::Target),
    MessageInfo(message_info::Target),
    ForwardBatch(forward_batch::Target),
    LinkedDownload(u64),
    LinkedLocation(u64),
    LinkedPreview(u64),
    LinkedReply(u64),
    LinkedStar(u64),
    LinkedReact(u64),
    LinkedGroupSender(u64),
    LinkedReactionDetails(u64),
    LinkedPin(u64),
    LinkedReadReceipt(u64),
    LinkedDeleteForMe(u64),
    LinkedPollVote(u64),
    LinkedOwn(u64, bool),
    LinkedOwnForward(u64),
    LinkedOwnCopy(u64),
    LinkedGroupReceipts(u64),
    LinkedQuoteJump(u64, u64),
}

#[derive(Clone, Copy)]
enum Action {
    Jump(u64),
    Reply(u64),
    React(u64, &'static str),
    Star(u64),
    DurableStar(StarIntent),
    DurableForward(u64),
    QueuedEdit(u64),
    QueuedCancel(u64),
    LocalReaction(local_reactions::Target),
    WorkspacePin(workspace_pin_set::Target),
    MessageInfo(message_info::Target),
    ForwardBatch(forward_batch::Target),
    LinkedDownload(u64),
    LinkedLocation(u64),
    LinkedPreview(u64),
    LinkedReply(u64),
    LinkedStar(u64),
    LinkedReact(u64),
    LinkedGroupSender(u64),
    LinkedReactionDetails(u64),
    LinkedPin(u64),
    LinkedReadReceipt(u64),
    LinkedDeleteForMe(u64),
    LinkedPollVote(u64),
    LinkedOwn(u64, bool),
    LinkedOwnForward(u64),
    LinkedOwnCopy(u64),
    LinkedGroupReceipts(u64),
    LinkedQuoteJump(u64, u64),
    Edit(u64),
    Delete(u64),
    ImagePreview(u64),
}

fn linked_reaction_summary(message: &Message) -> Option<String> {
    let mut text = String::new();
    for (glyph, count) in ["👍", "❤️", "😂", "😮", "😢", "🙏", "🔥"]
        .into_iter()
        .zip(message.linked_reactions)
    {
        if count == 0 {
            continue;
        }
        if !text.is_empty() {
            text.push_str("   ");
        }
        text.push_str(glyph);
        if count > 1 {
            use std::fmt::Write;
            if count > 99 {
                text.push_str(" 99+");
            } else {
                let _ = write!(text, " {count}");
            }
        }
    }
    (!text.is_empty()).then_some(text)
}

fn reaction_color(emoji: &str, p: &Palette) -> Color32 {
    match emoji {
        "❤️" => Color32::from_rgb(218, 76, 95),
        "😂" => Color32::from_rgb(220, 151, 38),
        "🔥" => Color32::from_rgb(230, 107, 53),
        _ => p.accent,
    }
}

fn retire_linked_popup(ui: &Ui, owner: Id) {
    ui.memory_mut(|memory| {
        if memory.is_popup_open(owner) {
            memory.close_popup();
        }
    });
    ui.ctx().request_repaint();
}

fn message_actions_id(ui: &Ui, row: u64) -> Id {
    ui.make_persistent_id((
        "message-actions",
        crate::shell::view_session_id(ui.ctx()),
        row,
    ))
}

fn actions(
    ui: &Ui,
    p: &Palette,
    bubble: Rect,
    m: &Message,
    menu: ActionMenu<'_>,
    keyboard: &mut linked_focus::Rows,
) -> Option<Action> {
    if matches!(&menu, ActionMenu::Durable(menu) if menu.own_device_history) {
        return None; // An observed copy is history, not permission for actions.
    }
    let x = if m.mine {
        bubble.left() - 17.
    } else {
        bubble.right() + 17.
    };
    let center = pos2(x, bubble.top().max(ui.clip_rect().top()) + 18.);
    let button = Rect::from_center_size(center, vec2(32., 32.));
    let id = message_actions_id(ui, m.id);
    let popup = id.with("menu");
    // The original popup owns this entire pass, including its closing
    // click. Never let a sibling bubble replace its saved action targets.
    if let ActionMenu::Durable(menu) = menu
        && menu.linked_menu_owner.is_some_and(|owner| owner != popup)
    {
        return None;
    }
    let managed = match menu {
        ActionMenu::Durable(menu) => keyboard.register(ui, id, bubble.union(button), m, menu),
        ActionMenu::Sample => false,
    };
    let mut response = ui
        .interact(bubble.union(button), id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Message actions")
    });
    // F6 owns keyboard activation on just its focused row. Pointer clicks
    // and native Tab navigation retain their usual handling.
    let primary = if managed {
        response.clicked_by(egui::PointerButton::Primary)
    } else {
        response.clicked()
    };
    let opened = if primary || response.secondary_clicked() {
        let opened = !ui.memory(|memory| memory.is_popup_open(popup));
        ui.memory_mut(|memory| memory.toggle_popup(popup));
        ui.ctx().request_repaint();
        opened
    } else {
        false
    };
    if opened && let ActionMenu::Durable(menu) = menu {
        let scope = message_menu_id(ui.ctx());
        ui.data_mut(|data| data.insert_temp(scope, menu.snapshot(m.id, popup)));
    }
    if managed && response.has_focus() {
        ui.painter()
            .rect_stroke(bubble, 9, (2., p.accent), StrokeKind::Inside);
        ui.painter().circle_stroke(center, 13., (1.5, p.accent));
    }
    if response.hovered() || response.has_focus() || ui.memory(|memory| memory.is_popup_open(popup))
    {
        for dx in [-5., 0., 5.] {
            ui.painter()
                .circle_filled(center + vec2(dx, 0.), 1.6, p.muted);
        }
    }
    response.rect = button;
    let placement = if center.y > ui.clip_rect().center().y {
        egui::AboveOrBelow::Above
    } else {
        egui::AboveOrBelow::Below
    };
    keyboard
        .show_popup(ui, popup, &response, placement, |keyboard, ui| {
            // Opening, stepping and revealing a keyboard-owned menu never
            // pass their input on to an action.
            let opened = opened || keyboard.blocks_menu_activation(ui.ctx());
            let mut menu_response =
                |ui: &mut Ui, label: &str, p: &Palette| keyboard.menu_button(ui, popup, label, p);
            let mut action = None;
            if let ActionMenu::Durable(&DurableActionMenu {
                reply,
                local_copy,
                linked_own_copy,
                forward,
                queued_text_actions,
                reaction_target,
                workspace_pin_target,
                message_info_target,
                forward_batch_target,
                linked_download,
                linked_preview,
                linked_reply,
                linked_star,
                linked_react,
                linked_pin,
                linked_group_sender,
                linked_reaction_details,
                linked_read_receipt,
                linked_delete_for_me,
                linked_own,
                linked_own_forward,
                linked_group_receipts,
                chat,
                selection,
                star,
                notice,
                ..
            }) = menu
            {
                if reply && menu_row(ui, "Reply", p) {
                    action = Some(Action::Reply(m.id));
                }
                if local_copy && !m.revoked_on_whatsapp && menu_row(ui, "Copy text", p) {
                    ui.ctx().copy_text(m.text.clone());
                }
                if linked_own_copy {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_own_copy == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Copy text", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedOwnCopy(m.id));
                        }
                    }
                }
                if forward && menu_row(ui, "Forward text…", p) {
                    action = Some(Action::DurableForward(m.id));
                }
                if let Some(target) = forward_batch_target {
                    let owner = message_menu_id(ui.ctx());
                    let owned = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|menu| {
                            menu.popup == popup && menu.forward_batch_target == Some(target)
                        });
                    if owned {
                        let button = menu_response(ui, target.label(), p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            action = Some(Action::ForwardBatch(target));
                        }
                    }
                }
                if linked_reply {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_reply == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Reply on WhatsApp…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedReply(m.id));
                        }
                    }
                }
                if linked_group_receipts {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_group_receipts == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "WhatsApp message info…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedGroupReceipts(m.id));
                        }
                    }
                }
                if linked_own_forward {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_own_forward == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Forward your text on WhatsApp…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedOwnForward(m.id));
                        }
                    }
                }
                if linked_own != (false, false) {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_own == Some((m.id, linked_own))
                        });
                    if scoped {
                        for (visible, delete, label) in [
                            (linked_own.0, false, "Edit on WhatsApp…"),
                            (linked_own.1, true, "Delete for everyone on WhatsApp…"),
                        ] {
                            if !visible {
                                continue;
                            }
                            let button = menu_response(ui, label, p);
                            if !opened && local_reactions::menu_activated(ui, button) {
                                ui.memory_mut(|memory| {
                                    if memory.is_popup_open(popup) {
                                        memory.close_popup();
                                    }
                                });
                                action = Some(Action::LinkedOwn(m.id, delete));
                            }
                        }
                    }
                }
                if linked_group_sender {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_group_sender == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Saved messages by this sender…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedGroupSender(m.id));
                        }
                    }
                }
                if linked_reaction_details {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_reaction_details == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "WhatsApp reaction details…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedReactionDetails(m.id));
                        }
                    }
                }
                for (enabled, label, intent) in [
                    (
                        linked_react,
                        "React on WhatsApp…",
                        Action::LinkedReact(m.id),
                    ),
                    (
                        linked_pin,
                        "Pin or unpin on WhatsApp…",
                        Action::LinkedPin(m.id),
                    ),
                ] {
                    if !enabled {
                        continue;
                    }
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            let target = if matches!(&intent, Action::LinkedPin(_)) {
                                state.linked_pin
                            } else {
                                state.linked_react
                            };
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && target == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, label, p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(intent);
                        }
                    }
                }
                if linked_delete_for_me {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_delete_for_me == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Delete for me on WhatsApp…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedDeleteForMe(m.id));
                        }
                    }
                }
                if linked_read_receipt {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_read_receipt == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Send WhatsApp read receipt…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedReadReceipt(m.id));
                        }
                    }
                }
                if linked_star {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_star == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "WhatsApp star…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedStar(m.id));
                        }
                    }
                }
                if linked_preview {
                    let owner = message_menu_id(ui.ctx());
                    let scoped = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|state| {
                            state.chat == chat
                                && state.selection == selection
                                && state.popup == popup
                                && state.linked_preview == Some(m.id)
                        });
                    if scoped {
                        let button = menu_response(ui, "Link preview details…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedPreview(m.id));
                        }
                    }
                }
                if linked_download {
                    let owner = message_menu_id(ui.ctx());
                    let owned = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|scope| {
                            scope.chat == chat
                                && scope.selection == selection
                                && scope.popup == popup
                                && scope.linked_download == Some(m.id)
                        });
                    if owned {
                        let button = menu_response(ui, "Download attachment…", p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            ui.memory_mut(|memory| {
                                if memory.is_popup_open(popup) {
                                    memory.close_popup();
                                }
                            });
                            action = Some(Action::LinkedDownload(m.id));
                        }
                    }
                }
                if queued_text_actions && menu_row(ui, "Edit queued text…", p) {
                    action = Some(Action::QueuedEdit(m.id));
                }
                if queued_text_actions && menu_row(ui, "Cancel local delivery…", p) {
                    action = Some(Action::QueuedCancel(m.id));
                }
                if let Some(target) = reaction_target {
                    let owner = message_menu_id(ui.ctx());
                    let owned = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|menu| {
                            menu.popup == popup && menu.reaction_target == Some(target)
                        });
                    if owned {
                        let button = menu_response(ui, local_reactions::MENU, p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            action = Some(Action::LocalReaction(target));
                        }
                    }
                }
                if let Some(target) = workspace_pin_target {
                    let owner = message_menu_id(ui.ctx());
                    let owned = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|menu| {
                            menu.popup == popup && menu.workspace_pin_target == Some(target)
                        });
                    if owned {
                        let button = menu_response(ui, workspace_pin_set::ACTION, p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            action = Some(Action::WorkspacePin(target));
                        }
                    }
                }
                if let Some(target) = message_info_target {
                    let owner = message_menu_id(ui.ctx());
                    let owned = ui
                        .data(|data| data.get_temp::<DurableMessageMenu>(owner))
                        .is_some_and(|menu| {
                            menu.popup == popup && menu.message_info_target == Some(target)
                        });
                    if owned {
                        let button = menu_response(ui, message_info::ACTION, p);
                        if !opened && local_reactions::menu_activated(ui, button) {
                            action = Some(Action::MessageInfo(target));
                        }
                    }
                }
                if let Some(star) = star {
                    ui.separator();
                    match if opened { StarMenu::Checking } else { star } {
                        StarMenu::Ready(starred) => {
                            let label = if starred { "Unstar" } else { "Star" };
                            if menu_row(ui, label, p) {
                                action = Some(Action::DurableStar(StarIntent::Set(m.id, !starred)));
                            }
                        }
                        StarMenu::Check | StarMenu::Retry => {
                            if menu_row(ui, "Check star status", p) {
                                action = Some(Action::DurableStar(StarIntent::Probe(m.id)));
                            }
                        }
                        StarMenu::Checking => {
                            ui.weak("Checking star…");
                        }
                        StarMenu::Saving => {
                            ui.weak("Saving star…");
                        }
                    }
                    if !opened && let Some(notice) = notice {
                        ui.weak(notice);
                    }
                    if menu_row(ui, "Saved stars…", p) {
                        action = Some(Action::DurableStar(StarIntent::OpenSaved));
                    }
                }
                if action.is_none() {
                    keyboard.cancel_menu(ui, popup);
                }
                return action;
            }
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 4.;
                for (emoji, label) in [
                    ("❤️", "Love"),
                    ("👍", "Like"),
                    ("😂", "Laugh"),
                    ("🙏", "Thanks"),
                    ("🔥", "Fire"),
                ] {
                    let (rect, response) = ui.allocate_exact_size(vec2(35., 35.), Sense::click());
                    response.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label)
                    });
                    if response.hovered()
                        || response.has_focus()
                        || m.reaction.as_deref() == Some(emoji)
                    {
                        ui.painter().circle_filled(rect.center(), 17., p.tint);
                    }
                    ui.painter().text(
                        rect.center(),
                        Align2::CENTER_CENTER,
                        emoji.trim_end_matches('\u{fe0f}'),
                        FontId::proportional(19.),
                        reaction_color(emoji, p),
                    );
                    if response.on_hover_text(label).clicked() {
                        action = Some(Action::React(m.id, emoji));
                    }
                }
            });
            ui.separator();
            if menu_row(ui, "Reply", p) {
                action = Some(Action::Reply(m.id));
            }
            if menu_row(ui, "Copy text", p) {
                ui.ctx().copy_text(m.text.clone());
            }
            if menu_row(ui, if m.starred { "Unstar" } else { "Star" }, p) {
                action = Some(Action::Star(m.id));
            }
            if m.mine {
                ui.separator();
                if menu_row(ui, "Edit message", p) {
                    action = Some(Action::Edit(m.id));
                }
                if menu_row(ui, "Delete message…", p) {
                    action = Some(Action::Delete(m.id));
                }
            }
            action
        })
        .flatten()
        .or((opened && matches!(menu, ActionMenu::Durable(_)))
            .then_some(Action::DurableStar(StarIntent::Probe(m.id))))
}

#[derive(Clone, Copy, Default)]
struct ViewportMessage {
    id: u64,
    top: f32,
}

#[cfg(test)]
pub(crate) fn visible_timeline_message(ctx: &egui::Context, chat: u64) -> Option<(u64, f32)> {
    ctx.data(|data| data.get_temp::<ViewportMessage>(Id::new(("timeline-visible", chat))))
        .map(|anchor| (anchor.id, anchor.top))
}

pub(crate) fn preserve_earlier_scroll(ctx: &egui::Context, chat: u64) {
    ctx.data_mut(|data| {
        if let Some(anchor) = data.get_temp::<ViewportMessage>(Id::new(("timeline-visible", chat)))
        {
            data.insert_temp(Id::new(("timeline-prepend", chat)), anchor);
        }
    });
}

pub fn show(ui: &mut Ui, model: &mut Model, durable: Option<&crate::durable_text::DurableText>) {
    draw_timeline(
        ui,
        model,
        durable,
        ViewPlan::None,
        TimelineOptions::default(),
    );
}

#[derive(Default)]
pub(crate) struct TimelineOptions {
    pub(crate) observe: bool,
    pub(crate) linked_keyboard: bool,
    pub(crate) queued_text_actions: bool,
    pub(crate) reactions_allowed: bool,
    pub(crate) reaction_rows: Option<local_reactions::Visible>,
    pub(crate) workspace_pin_visit: Option<PinVisit>,
    pub(crate) message_info_visit: Option<message_info::Visit>,
    pub(crate) forward_batch_visit: Option<forward_batch::Visit>,
    pub(crate) linked_download: bool,
    pub(crate) linked_location: bool,
    pub(crate) linked_preview: bool,
    pub(crate) linked_quote_jump: bool,
    pub(crate) linked_reply: bool,
    pub(crate) linked_star: bool,
    pub(crate) linked_react: bool,
    pub(crate) linked_group_sender: bool,
    pub(crate) linked_reaction_details: bool,
    pub(crate) linked_read_receipt: bool,
    pub(crate) linked_delete_for_me: bool,
    pub(crate) linked_poll_vote: bool,
    pub(crate) linked_own: bool,
    pub(crate) linked_own_forward: bool,
    pub(crate) linked_own_copy: bool,
    pub(crate) watch_copy_row: Option<u64>,
}

#[derive(Default)]
pub(crate) struct TimelineOutput {
    pub(crate) reading: ViewChange,
    pub(crate) intent: Option<DurableMessageIntent>,
    pub(crate) visible_copy_row: Option<u64>,
    pub(crate) reaction_rows: Option<local_reactions::Visible>,
}

pub(crate) fn show_reading(
    ui: &mut Ui,
    model: &mut Model,
    durable: &crate::durable_text::DurableText,
    plan: ViewPlan,
    options: TimelineOptions,
) -> TimelineOutput {
    draw_timeline(ui, model, Some(durable), plan, options)
}

#[derive(Clone, Copy)]
struct ReadingMotion {
    owner: u128,
    selection: u64,
    area: Id,
    wheel: bool,
    drag: bool,
}

fn draw_timeline(
    ui: &mut Ui,
    model: &mut Model,
    durable: Option<&crate::durable_text::DurableText>,
    plan: ViewPlan,
    options: TimelineOptions,
) -> TimelineOutput {
    let TimelineOptions {
        observe,
        linked_keyboard,
        queued_text_actions: allow_queued_text_actions,
        reactions_allowed,
        mut reaction_rows,
        workspace_pin_visit,
        message_info_visit,
        forward_batch_visit,
        linked_download,
        linked_location,
        linked_preview,
        linked_quote_jump,
        linked_reply,
        linked_star,
        linked_react,
        linked_group_sender,
        linked_reaction_details,
        linked_read_receipt,
        linked_delete_for_me,
        linked_poll_vote,
        linked_own,
        linked_own_forward,
        linked_own_copy,
        watch_copy_row,
    } = options;
    let area = ui.available_rect_before_wrap();
    let p = palette(model.dark);
    let queue_dialog = durable.is_some_and(|session| session.scoped_editor_open());
    let target = if queue_dialog
        || durable
            .is_some_and(|session| session.message_stars_open() || session.forward_dialog_open())
    {
        None
    } else {
        model.jump_to.take()
    };
    let historical = durable.and_then(|session| session.context_chat(model.active));
    let chat = historical
        .map(|(chat, _)| chat)
        .or_else(|| model.chats.iter().find(|c| c.id == model.active));
    let selection = crate::shell::selection_generation(ui.ctx());
    let linked_menu_owner = durable
        .filter(|store| store.is_whatsapp_chat(model.active))
        .and_then(|_| durable_message_popup(ui.ctx(), model.active, selection));
    let Some(chat) = chat.filter(|chat| !chat.messages.is_empty()) else {
        linked_focus::Rows::begin(ui, None, None);
        if let Some(owner) = linked_menu_owner {
            retire_linked_popup(ui, owner);
        }
        let label = if chat.is_some() {
            "No messages yet"
        } else {
            "Choose a conversation"
        };
        ui.painter().text(
            area.center(),
            Align2::CENTER_CENTER,
            label,
            FontId::proportional(16.),
            p.muted,
        );
        if durable.is_none() {
            message_dialog::show(ui, model, &p);
        }
        return TimelineOutput {
            reaction_rows,
            ..TimelineOutput::default()
        };
    };
    let flash = Id::new(("flash-message", chat.id));
    let now = ui.input(|input| input.time);
    if let Some(id) = target {
        ui.data_mut(|d| d.insert_temp(flash, (id, now + 1.4)));
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(1450));
    }
    let find = find_id(ui.ctx(), chat.id);
    let highlighted = ui.data(|d| {
        d.get_temp::<(u64, f64)>(flash)
            .filter(|(_, until)| *until > now)
            .map(|(id, _)| id)
            .or_else(|| d.get_temp::<Find>(find)?.hit)
            .or_else(|| durable.and_then(|store| store.linked_find_highlight(chat.id)))
    });

    let mut action = None;
    let restore = durable.filter(|_| !queue_dialog).and_then(|_| {
        ui.data_mut(|data| {
            data.remove_temp::<ViewportMessage>(Id::new(("timeline-prepend", chat.id)))
        })
    });
    let mut visible = None;
    let mut visible_copy_row = None;
    let saved_anchor = match plan {
        ViewPlan::Anchor { message, top } => Some(ViewportMessage { id: message, top }),
        _ => None,
    };
    let restore = saved_anchor.or(restore);
    let jump_latest = matches!(plan, ViewPlan::Latest);
    let observe = observe
        && target.is_none()
        && restore.is_none()
        && !jump_latest
        && historical.is_none_or(|(_, anchor)| anchor.is_none());
    let wheel_before = ui.input(|input| input.smooth_scroll_delta.y);
    let mut measured = Vec::new();
    let mut original_offset = 0.0;
    let mut observed_height = 0.0;
    let latest_tail = model
        .chats
        .iter()
        .find(|candidate| candidate.id == chat.id)
        .and_then(|active| active.messages.last().map(|row| row.id));
    let mut follow_latest = false;
    // Disable stickiness during an explicit jump: otherwise a previous
    // bottom anchor would override the search/quote target in this frame.
    let scroll = egui::ScrollArea::vertical();
    let scroll = if let Some((_, Some(anchor))) = historical {
        scroll.id_salt(("historical-context", chat.id, anchor))
    } else {
        scroll.id_salt(("conversation", chat.id))
    };
    let mut owner_visible = false;
    let mention_scope = historical.is_none()
        && durable
            .is_some_and(|store| crate::inbox::ordinary_linked_route(ui.ctx(), store, chat.id));
    let keyboard_scope = durable
        .filter(|store| {
            linked_keyboard
                && mention_scope
                && (observe
                    || (linked_menu_owner.is_some()
                        && target.is_none()
                        && restore.is_none()
                        && !jump_latest))
                && store.is_workspace()
                && store.archive_contains(chat.id, false)
                && model.active_id() == Some(chat.id)
        })
        .map(|store| {
            Id::new((
                ui.ctx().viewport_id(),
                crate::shell::view_session_id(ui.ctx()),
                store.reading_scope_nonce(),
                crate::inbox::linked_focus_route(ui.ctx()),
                chat.id,
                selection,
            ))
        });
    let mut keyboard = linked_focus::Rows::begin(ui, keyboard_scope, linked_menu_owner);
    let allow_forward =
        durable.is_some_and(|session| session.may_forward_visible_text(ui.ctx(), model));
    let allow_reply = durable
        .is_some_and(|session| !session.locked(model.active) && session.can_queue(model.active));
    let output = scroll
        .auto_shrink([false, false])
        .stick_to_bottom(
            target.is_none() && historical.is_none() && restore.is_none() && !jump_latest,
        )
        .animated(false)
        .show_viewport(ui, |ui, viewport| {
            original_offset = viewport.min.y;
            observed_height = ui.clip_rect().height();
            ui.spacing_mut().item_spacing.y = 0.;
            let width = ui.available_width();
            let inset = (width * 0.045).clamp(14., 38.);
            let max_body = ((width - 2. * inset) * 0.77 - 2. * PAD).clamp(96., 540.);
            ui.add_space(5.);
            let separate_author = durable.is_some_and(|d| d.is_whatsapp_group(chat.id));
            for (index, m) in chat.messages.iter().enumerate() {
                let previous = index.checked_sub(1).map(|i| &chat.messages[i]);
                if previous.is_none_or(|prev| prev.day != m.day) {
                    day_marker(ui, &m.day, &p);
                } else {
                    ui.add_space(
                        if !separate_author && previous.is_some_and(|prev| grouped(prev, m)) {
                            4.
                        } else {
                            14.
                        },
                    );
                }
                let location_row = durable.is_some_and(|store| store.is_linked_location(m.id));
                let decor = RowDecor {
                    mentioned_you: mention_scope
                        && !m.mine
                        && !m.edited_on_whatsapp
                        && !m.revoked_on_whatsapp
                        && durable
                            .is_some_and(|store| store.has_saved_group_mention(chat.id, m.id)),
                    linked_text: durable
                        .is_some_and(|store| store.is_linked_bubble_text(chat.id, m)),
                    linked_location: location_row,
                    view_location: linked_location
                        && location_row
                        && historical.is_none()
                        && !m.revoked_on_whatsapp
                        && !m.edited_on_whatsapp
                        && !m.mine,
                    vote_poll: linked_poll_vote
                        && m.is_linked_poll()
                        && historical.is_none()
                        && !m.mine
                        && !m.edited_on_whatsapp,
                    status: if m.revoked_on_whatsapp {
                        None
                    } else if m.edited_on_whatsapp {
                        Some("Edited on WhatsApp")
                    } else {
                        durable.and_then(|store| store.status_in_chat(chat.id, m.id))
                    },
                    separate_author,
                    image: durable.is_some_and(|store| store.is_image(m.id)),
                    forwarded: durable.is_some() && m.forwarded_locally,
                    local_edit: durable.is_some() && m.edited,
                    starred: durable.map_or(m.starred, |session| {
                        session.message_star_glyph(chat.id, selection, m.id)
                    }),
                };
                let row = Row::measure(ui, chat, index, max_body, &p, decor);
                let (slot, _) = ui.allocate_exact_size(vec2(width, row.size.y), Sense::hover());
                let x = if m.mine {
                    slot.right() - row.size.x - inset
                } else {
                    slot.left() + inset
                };
                let bubble = Rect::from_min_size(pos2(x, slot.top()), row.size);
                if durable.is_some() {
                    let clip = ui.clip_rect();
                    if observe {
                        measured.push((
                            m.id,
                            bubble.top() - clip.top(),
                            bubble.bottom() - clip.top(),
                        ));
                    }
                    if visible.is_none() && bubble.intersects(clip) {
                        visible = Some(ViewportMessage {
                            id: m.id,
                            top: bubble.top() - clip.top(),
                        });
                    }
                    if let Some(anchor) = restore.filter(|anchor| anchor.id == m.id) {
                        let delta = bubble.top() - clip.top() - anchor.top;
                        if delta.abs() > 0.5 {
                            ui.scroll_with_delta(vec2(0., -delta));
                            // The scroll state is committed at the end of the
                            // ScrollArea. Repaint with it before presenting.
                            ui.ctx().request_discard("Restore older-history viewport");
                        }
                    }
                }

                if target == Some(m.id) && index + 1 != chat.messages.len() {
                    ui.scroll_to_rect(bubble, Some(Align::Center));
                }
                if ui.is_rect_visible(bubble.expand(18.)) {
                    let durable_menu = durable.map(|session| {
                        let linked = session.is_whatsapp_chat(chat.id);
                        let (star, notice) = if linked {
                            (None, None)
                        } else {
                            let (star, notice) =
                                session.message_star_menu(chat.id, selection, m.id);
                            (Some(star), notice)
                        };
                        let (reaction_target, reaction_badge) = reaction_rows
                            .as_mut()
                            .filter(|_| !linked)
                            .map_or((None, None), |rows| session.local_reaction_row(rows, m.id));
                        let own_device_history = linked && session.is_own_device_history(m.id);
                        if let Some(owner) = linked_menu_owner
                            && !own_device_history
                            && !m.revoked_on_whatsapp
                            && !m.is_linked_poll()
                            && !row.linked_location
                            && ui.is_rect_visible(bubble)
                            && message_actions_id(ui, m.id).with("menu") == owner
                        {
                            owner_visible = true;
                        }
                        let copy_own = linked
                            && linked_own_copy
                            && ui.is_rect_visible(bubble)
                            && session.linked_own_copy_candidate(chat.id, m);
                        if copy_own && watch_copy_row == Some(m.id) {
                            visible_copy_row = Some(m.id);
                        }
                        DurableActionMenu {
                            linked_menu_owner,
                            local_copy: !session.uses_linked_clipboard_policy(chat.id, m.id),
                            linked_own_copy: copy_own,
                            reaction_target: reaction_target.filter(|_| reactions_allowed),
                            workspace_pin_target: workspace_pin_visit
                                .filter(|_| !linked)
                                .and_then(|visit| session.workspace_pin_target(visit, chat.id, m)),
                            message_info_target: message_info_visit
                                .filter(|_| !linked && ui.is_rect_visible(bubble))
                                .and_then(|visit| {
                                    session.message_info_target(visit, chat.id, m.id)
                                }),
                            forward_batch_target: forward_batch_visit
                                .filter(|_| !linked && ui.is_rect_visible(bubble))
                                .and_then(|visit| session.forward_batch_target(visit, chat.id, m)),
                            linked_chat: linked,
                            own_device_history,
                            linked_quote_jump: linked_quote_jump && !m.revoked_on_whatsapp,
                            linked_preview: linked
                                && linked_preview
                                && !m.mine
                                && !m.revoked_on_whatsapp
                                && !m.edited_on_whatsapp
                                && session.has_saved_link_preview(m.id)
                                && ui.is_rect_visible(bubble),
                            linked_reply: linked
                                && linked_reply
                                && session.can_linked_reply(m)
                                && ui.is_rect_visible(bubble),
                            linked_group_receipts: linked_own
                                && ui.is_rect_visible(bubble)
                                && session.group_receipt_info_available(chat.id, m),
                            linked_own_forward: linked
                                && linked_own_forward
                                && ui.is_rect_visible(bubble)
                                && session.linked_intact_own_direct_text(chat.id, m),
                            linked_own: if linked && linked_own && ui.is_rect_visible(bubble) {
                                session.linked_own_actions(chat.id, m)
                            } else {
                                (false, false)
                            },
                            linked_group_sender: linked
                                && linked_group_sender
                                && session.linked_group_sender_candidate(m)
                                && ui.is_rect_visible(bubble),
                            linked_reaction_details: linked
                                && linked_reaction_details
                                && session.linked_reaction_details_candidate(m)
                                && ui.is_rect_visible(bubble),
                            linked_react: linked
                                && linked_react
                                && session.can_linked_reply(m)
                                && ui.is_rect_visible(bubble),
                            linked_pin: linked
                                && linked_react
                                && (session.can_linked_reply(m)
                                    || session.linked_own_copy_candidate(chat.id, m))
                                && ui.is_rect_visible(bubble),
                            linked_delete_for_me: linked
                                && linked_delete_for_me
                                && ((!m.mine
                                    && !m.revoked_on_whatsapp
                                    && !m.edited_on_whatsapp
                                    && session.is_linked_incoming_text(m.id))
                                    || session.linked_intact_own_direct_text(chat.id, m))
                                && ui.is_rect_visible(bubble),
                            linked_read_receipt: linked
                                && !m.revoked_on_whatsapp
                                && !m.edited_on_whatsapp
                                && linked_read_receipt
                                && session.is_linked_incoming_text(m.id)
                                && ui.is_rect_visible(bubble),
                            linked_star: linked
                                && !m.revoked_on_whatsapp
                                && !m.edited_on_whatsapp
                                && linked_star
                                && (session.is_linked_incoming_text(m.id)
                                    || session.linked_own_copy_candidate(chat.id, m)
                                    || session.linked_intact_own_group_text(chat.id, m))
                                && ui.is_rect_visible(bubble),
                            linked_download: linked
                                && !m.revoked_on_whatsapp
                                && linked_download
                                && session.is_linked_attachment(m.id)
                                && ui.is_rect_visible(bubble),
                            reaction_badge,
                            reply: allow_reply && !linked,
                            forward: allow_forward
                                && !linked
                                && !row.image
                                && !m.text.trim().is_empty()
                                && !session.is_canceled_locally(m.id),
                            queued_text_actions: allow_queued_text_actions
                                && !linked
                                && session.is_queued_text_candidate(m),
                            chat: chat.id,
                            selection,
                            star,
                            notice,
                        }
                    });
                    let menu = durable_menu
                        .as_ref()
                        .map_or(ActionMenu::Sample, ActionMenu::Durable);
                    action = row
                        .draw(
                            ui,
                            &p,
                            bubble,
                            highlighted == Some(m.id),
                            menu,
                            &mut keyboard,
                        )
                        .or(action);
                }
                if durable.is_none() && m.reaction.is_some() {
                    ui.add_space(16.);
                }
            }
            ui.add_space(18.);
            if jump_latest || chat.messages.last().is_some_and(|m| target == Some(m.id)) {
                ui.scroll_to_cursor(Some(Align::Max));
                if jump_latest {
                    ui.ctx().request_discard("Restore latest reading position");
                }
            }
        });
    // A removal or a scroll can retire the row before its popup widget
    // runs. Do not strand the workspace lock or close a replacement popup.
    if let Some(owner) = linked_menu_owner
        && !owner_visible
    {
        retire_linked_popup(ui, owner);
    }
    if durable.is_some() && restore.is_none() {
        ui.data_mut(|data| {
            let key = Id::new(("timeline-visible", chat.id));
            if let Some(anchor) = visible {
                data.insert_temp(key, anchor);
            } else {
                data.remove_temp::<ViewportMessage>(key);
            }
        });
    }
    let mut jump_button = None;
    if historical.is_none()
        && output.content_size.y - output.state.offset.y - output.inner_rect.height() > 72.
    {
        let center = output.inner_rect.right_bottom() - vec2(35., 32.);
        ui.painter().circle_filled(center, 17., p.surface);
        ui.painter().circle_stroke(center, 17., (1., p.stroke));
        let down = control(ui, center, "Jump to latest message", &p);
        jump_button = Some(down.rect.expand(1.));
        ui.painter().add(egui::Shape::line(
            vec![
                center + vec2(-6., -3.),
                center + vec2(0., 3.),
                center + vec2(6., -3.),
            ],
            (1.8, p.ink),
        ));
        if down.clicked() {
            action = chat.messages.last().map(|m| Action::Jump(m.id));
            follow_latest = observe && action.is_some();
        }
    }
    let delta = output.state.offset.y - original_offset;
    keyboard.finish(
        ui,
        output.inner_rect,
        action.is_none() && delta.abs() <= 0.01 && output.state.velocity().y.abs() <= 0.01,
        jump_button,
    );
    let drag = |id| {
        ui.ctx().read_response(id).is_some_and(|response| {
            response.dragged()
                || response.drag_started()
                || response.drag_stopped()
                || response.clicked()
        })
    };
    let user_moved = durable.is_some_and(|session| {
        let owner = session.reading_scope_nonce();
        let selection = crate::shell::selection_generation(ui.ctx());
        let read_key = Id::new("active-reading-motion");
        let prior = ui
            .data(|data| data.get_temp::<ReadingMotion>(read_key))
            .filter(|prior| {
                prior.owner == owner && prior.selection == selection && prior.area == output.id
            });
        let (raw_wheel, consumed_wheel) = ui.input(|input| {
            (
                input.events.iter().any(|event| {
                    matches!(
                        event,
                        egui::Event::MouseWheel { delta, .. } if delta.y.abs() > 0.0
                    )
                }),
                wheel_before.abs() > 0.0 && input.smooth_scroll_delta.y != wheel_before,
            )
        });
        let wheel =
            observe && consumed_wheel && (raw_wheel || prior.is_some_and(|motion| motion.wheel));
        let dragged = observe
            && (drag(output.id.with("area"))
                || drag(output.id.with(1usize))
                || (prior.is_some_and(|motion| motion.drag)
                    && output.state.velocity().y.abs() > 0.0));
        ui.data_mut(|data| {
            data.insert_temp(
                read_key,
                ReadingMotion {
                    owner,
                    selection,
                    area: output.id,
                    wheel,
                    drag: dragged,
                },
            );
        });
        delta.abs() > 0.01 && (wheel || dragged)
    });
    let position = if follow_latest {
        Some(wasabi_backend::reading_positions::ReadingPosition::Latest)
    } else if user_moved {
        let after = measured.into_iter().find_map(|(id, top, bottom)| {
            let top = top - delta;
            (top < observed_height && bottom - delta > 0.0).then_some((id, top))
        });
        visible_checkpoint(
            after,
            chat.messages.last().map(|row| row.id),
            latest_tail,
            output.content_size.y - output.state.offset.y - output.inner_rect.height(),
        )
    } else {
        None
    };
    let mut intent = None;
    match action {
        Some(Action::Reply(id)) => {
            if durable.is_some() {
                // The active, scoped history page may contain a quote older
                // than the latest window. SQLite validates its conversation.
                model.selected_mut().reply_to = Some(id);
            } else {
                model.reply(id);
            }
            crate::composer::focus(ui, model.active);
        }
        Some(Action::Jump(id)) => model.jump_to = Some(id),
        Some(Action::React(id, emoji)) => model.react(id, emoji),
        Some(Action::Star(id)) => model.star(id),
        Some(Action::DurableStar(action)) => intent = Some(DurableMessageIntent::Star(action)),
        Some(Action::DurableForward(id)) => intent = Some(DurableMessageIntent::Forward(id)),
        Some(Action::QueuedEdit(id)) => intent = Some(DurableMessageIntent::QueuedEdit(id)),
        Some(Action::QueuedCancel(id)) => intent = Some(DurableMessageIntent::QueuedCancel(id)),
        Some(Action::LocalReaction(id)) => intent = Some(DurableMessageIntent::LocalReaction(id)),
        Some(Action::WorkspacePin(target)) => {
            intent = Some(DurableMessageIntent::WorkspacePin(target))
        }
        Some(Action::MessageInfo(target)) => {
            intent = Some(DurableMessageIntent::MessageInfo(target))
        }
        Some(Action::ForwardBatch(target)) => {
            intent = Some(DurableMessageIntent::ForwardBatch(target))
        }
        Some(Action::LinkedQuoteJump(source, target)) => {
            intent = Some(DurableMessageIntent::LinkedQuoteJump(source, target))
        }
        Some(Action::LinkedReply(message)) => {
            intent = Some(DurableMessageIntent::LinkedReply(message))
        }
        Some(Action::LinkedStar(message)) => {
            intent = Some(DurableMessageIntent::LinkedStar(message))
        }
        Some(Action::LinkedReact(message)) => {
            intent = Some(DurableMessageIntent::LinkedReact(message))
        }
        Some(Action::LinkedGroupSender(message)) => {
            intent = Some(DurableMessageIntent::LinkedGroupSender(message))
        }
        Some(Action::LinkedReactionDetails(message)) => {
            intent = Some(DurableMessageIntent::LinkedReactionDetails(message))
        }
        Some(Action::LinkedPin(message)) => intent = Some(DurableMessageIntent::LinkedPin(message)),
        Some(Action::LinkedPollVote(message)) => {
            intent = Some(DurableMessageIntent::LinkedPollVote(message))
        }
        Some(Action::LinkedDeleteForMe(message)) => {
            intent = Some(DurableMessageIntent::LinkedDeleteForMe(message))
        }
        Some(Action::LinkedReadReceipt(message)) => {
            intent = Some(DurableMessageIntent::LinkedReadReceipt(message))
        }
        Some(Action::LinkedGroupReceipts(message)) => {
            intent = Some(DurableMessageIntent::LinkedGroupReceipts(message))
        }
        Some(Action::LinkedOwn(message, delete)) => {
            intent = Some(DurableMessageIntent::LinkedOwn(message, delete))
        }
        Some(Action::LinkedOwnCopy(message)) => {
            intent = Some(DurableMessageIntent::LinkedOwnCopy(message))
        }
        Some(Action::LinkedOwnForward(message)) => {
            intent = Some(DurableMessageIntent::LinkedOwnForward(message))
        }
        Some(Action::LinkedPreview(message)) => {
            intent = Some(DurableMessageIntent::LinkedPreview(message))
        }
        Some(Action::LinkedLocation(message)) => {
            intent = Some(DurableMessageIntent::LinkedLocation(message))
        }
        Some(Action::LinkedDownload(message)) => {
            intent = Some(DurableMessageIntent::LinkedDownload(message))
        }
        Some(Action::Edit(id)) => message_dialog::open(ui, model, id, false),
        Some(Action::Delete(id)) => message_dialog::open(ui, model, id, true),
        Some(Action::ImagePreview(id)) => {
            crate::durable_text::media::view_png(ui.ctx(), model.active, id)
        }
        None => {}
    }
    if action.is_some() {
        ui.ctx().request_repaint();
    }
    if durable.is_none() {
        message_dialog::show(ui, model, &p);
    }
    TimelineOutput {
        reading: ViewChange { position },
        intent,
        visible_copy_row,
        reaction_rows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Context, Event, RawInput, UiBuilder};

    #[test]
    fn message_runs_stop_at_a_new_day_author_or_long_pause() {
        let mut a = Model::default().selected().messages[0].clone();
        a.time = "09:58".into();
        let mut b = a.clone();
        b.time = "10:03".into();
        assert!(grouped(&a, &b));
        b.time = "10:04".into();
        assert!(!grouped(&a, &b));
        b.time = a.time.clone();
        b.day = "Other day".into();
        assert!(!grouped(&a, &b));
        b.day = a.day.clone();
        b.author.push('2');
        assert!(!grouped(&a, &b));
    }

    fn key(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            modifiers,
            physical_key: None,
            pressed: true,
            repeat: false,
        }
    }

    // Drive the same header and message widgets as the shell, including the
    // narrow layout. Returning the actual offset catches sticky-bottom jumps.
    fn frame(ctx: &Context, model: &mut Model, events: Vec<Event>) -> f32 {
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360., 360.))),
            events,
            ..Default::default()
        };
        let mut offset = 0.;
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    let (top, body) = ui.max_rect().split_top_bottom_at_y(68.);
                    let mut bar = ui.new_child(UiBuilder::new().max_rect(top));
                    header(&mut bar, model, None, false, true, None);
                    let mut pane = ui.new_child(UiBuilder::new().max_rect(body));
                    pane.set_clip_rect(body);
                    let id = pane.make_persistent_id(Id::new(("conversation", model.active)));
                    show(&mut pane, model, None);
                    if let Some(state) = egui::scroll_area::State::load(ctx, id) {
                        offset = state.offset.y;
                    }
                });
        });
        offset
    }

    #[test]
    fn find_jump_overrides_bottom_anchor_and_new_message_returns_to_latest() {
        let ctx = Context::default();
        let mut model = Model::default();
        for n in 0..32 {
            model.selected_mut().draft = if n == 0 || n == 31 {
                "café".into()
            } else {
                format!("Line {n}")
            };
            assert!(model.send());
        }
        let at_end = frame(&ctx, &mut model, vec![]);
        assert!(at_end > 900.);
        frame(&ctx, &mut model, vec![key(Key::F, Modifiers::COMMAND)]);
        frame(&ctx, &mut model, vec![Event::Text("CAFÉ".into())]);
        let earlier = frame(&ctx, &mut model, vec![key(Key::Enter, Modifiers::NONE)]);
        assert!(earlier < at_end - 600.);
        assert!(model.jump_to.is_none());
        frame(&ctx, &mut model, vec![key(Key::Escape, Modifiers::NONE)]);
        assert!(!find_open(&ctx, model.active));
        model.selected_mut().draft = "One more".into();
        assert!(model.send());
        assert!(frame(&ctx, &mut model, vec![]) > at_end);
    }
}
