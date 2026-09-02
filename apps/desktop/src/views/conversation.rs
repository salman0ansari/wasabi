//! Conversation pane: header, date-chipped timeline of variable-height
//! bubbles, and the scroll/anchor plumbing for history paging.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui::prelude::*;
use gpui::{
    Animation, AnimationExt, Context, ListSizingBehavior, ObjectFit, Role, StyledImage,
    ease_out_quint, list, px,
};
use gpui_component::input::Input;
use gpui_component::tooltip::Tooltip;
use gpui_component::{Icon, IconName};

use crate::state::chats;
use crate::state::messages::{self, TimelineItem};
use crate::theme;
use crate::views::avatar;
use crate::views::root::MainWindow;

const LOAD_OLDER_THRESHOLD: usize = 8;
const MESSAGE_GROUP_WINDOW_MS: i64 = 5 * 60 * 1_000;

pub fn conversation(
    this: &mut MainWindow,
    window: &mut gpui::Window,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let mut pane = gpui::div()
        .flex_1()
        .min_h(px(0.0))
        .flex()
        .flex_col()
        .bg(theme::wallpaper());

    let Some(_) = this.chats.selected.clone() else {
        pane = pane.child(empty_conversation());
        return pane;
    };

    pane = pane.child(header(this, cx));
    if this.conversation_search_open {
        pane = pane.child(conversation_search_bar(this, cx));
    }
    if !this.session.state.is_connected() {
        pane = pane.child(connection_banner(this, cx));
    }
    pane = pane.child(timeline(this, window, cx));
    pane = pane.child(crate::views::composer::composer_bar(this, window, cx));
    pane
}

fn connection_banner(this: &MainWindow, cx: &mut Context<MainWindow>) -> gpui::Div {
    let failed = matches!(
        this.session.state,
        wasabi_core::state::SessionState::Disconnected { .. }
            | wasabi_core::state::SessionState::Failed { .. }
    );
    let copy = this.session.recovery_copy();
    let action = copy.action;
    let action_label = copy.action_label;
    gpui::div()
        .min_h(px(34.0))
        .flex_shrink_0()
        .px(px(14.0))
        .py(px(8.0))
        .flex()
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .flex_wrap()
        .bg(if failed {
            theme::danger()
        } else {
            theme::warn()
        })
        .text_color(theme::text_on_accent())
        .text_size(px(theme::TEXT_SIZE_SM))
        .child(copy.banner_text())
        .when_some(action_label, |el, label| {
            el.child(
                gpui::div()
                    .id("session-recovery-action")
                    .cursor_pointer()
                    .rounded(px(theme::RADIUS_SM))
                    .px(px(8.0))
                    .py(px(3.0))
                    .bg(theme::surface())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(if failed {
                        theme::danger()
                    } else {
                        theme::accent_text()
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _, _, cx| match action {
                        crate::state::RecoveryAction::LinkDevice => this.request_pairing(cx),
                        crate::state::RecoveryAction::Retry => this.retry_session(cx),
                        crate::state::RecoveryAction::None => {}
                    })),
            )
        })
}

fn empty_conversation() -> gpui::Div {
    gpui::div()
        .flex_1()
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(theme::TEXT_SIZE))
        .text_color(theme::text_secondary())
        .child("Select a conversation to start messaging")
}

fn header(this: &mut MainWindow, cx: &mut Context<MainWindow>) -> gpui::Div {
    let selected = this
        .chats
        .selected
        .as_ref()
        .and_then(|id| this.chats.chats.iter().find(|c| c.id.as_str() == id));

    let (name, subtitle, initials, avatar_bg) = match selected {
        Some(chat) => {
            let name = chats::fallback_name(chat);
            let initials = messages::avatar_initials(chat);
            let subtitle = this
                .typing
                .get(chat.id.as_str())
                .map(|typing| typing.label(chats::is_group(chat.id.as_str())))
                .unwrap_or_else(|| messages::conversation_subtitle(chat));
            (name.clone(), subtitle, initials, theme::sender_color(&name))
        }
        None => match this.conversation_details.as_ref() {
            Some(wasabi_domain::ConversationDetails::Direct(contact)) => {
                let initials = contact
                    .display_name
                    .chars()
                    .next()
                    .unwrap_or('#')
                    .to_uppercase()
                    .to_string();
                let subtitle = contact
                    .phone_number
                    .as_ref()
                    .map(|number| format!("+{number}"))
                    .unwrap_or_else(|| "Contact".to_string());
                (
                    contact.display_name.clone(),
                    subtitle,
                    initials,
                    theme::sender_color(&contact.display_name),
                )
            }
            _ => (
                "Conversation".to_string(),
                String::new(),
                "#".to_string(),
                theme::skeleton(),
            ),
        },
    };
    let selected_chat = this.chats.selected.clone();
    let photo = selected_chat.as_deref().and_then(|id| this.avatar_path(id));

    let panel_open = this.show_right_panel;
    gpui::div()
        .flex()
        .items_center()
        .gap(px(10.0))
        .px(px(16.0))
        .h(px(theme::HEADER_H))
        .bg(theme::surface())
        .shadow(theme::header_shadow())
        .child(avatar::avatar_face(
            40.0,
            photo,
            initials,
            avatar_bg,
            theme::text_on_accent(),
            None,
        ))
        .child(
            gpui::div()
                .id("toggle-conversation-search")
                .cursor_pointer()
                .size(px(theme::ACTION_SIZE))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(this.conversation_search_open, |el| {
                    el.bg(theme::row_selected())
                })
                .hover(|s| s.bg(theme::row_hover()))
                .text_color(theme::text_secondary())
                .aria_label("Search this conversation")
                .tooltip(|window, cx| Tooltip::new("Search this conversation").build(window, cx))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.toggle_conversation_search(window, cx);
                }))
                .child(Icon::new(IconName::Search).size(px(18.0))),
        )
        .child(
            gpui::div()
                .flex_1()
                .min_w(px(0.0))
                .flex()
                .flex_col()
                .child(
                    gpui::div()
                        .truncate()
                        .text_size(px(theme::TEXT_NAME))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child(name),
                )
                .child(
                    gpui::div()
                        .truncate()
                        .text_size(px(theme::TEXT_SIZE_SM))
                        .text_color(theme::text_secondary())
                        .child(subtitle),
                ),
        )
        .child(
            gpui::div()
                .id("toggle-info")
                .cursor_pointer()
                .size(px(theme::ACTION_SIZE))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .when(panel_open, |el| el.bg(theme::row_selected()))
                .hover(|s| s.bg(theme::row_hover()))
                .text_color(theme::text_secondary())
                .on_click(cx.listener(|this, _, _, cx| {
                    this.toggle_right_panel(cx);
                }))
                .child(Icon::new(IconName::Info).size(px(18.0))),
        )
}

fn conversation_search_bar(this: &mut MainWindow, cx: &mut Context<MainWindow>) -> gpui::Div {
    let has_results = !this.conversation_search_hits.is_empty();
    let status = if this.conversation_search_loading {
        "Searching…".to_string()
    } else if let Some(error) = this.conversation_search_error.as_deref() {
        error.to_string()
    } else if this
        .conversation_search_input
        .read(cx)
        .value()
        .trim()
        .is_empty()
    {
        String::new()
    } else if this.conversation_search_hits.is_empty() {
        "No results".to_string()
    } else {
        let current = this.conversation_search_index.map_or(0, |index| index + 1);
        let suffix = if this.conversation_search_has_more {
            "+"
        } else {
            ""
        };
        format!(
            "{current} of {}{suffix}",
            this.conversation_search_hits.len()
        )
    };

    let nav_button = |id: &'static str, icon: IconName, label: &'static str, direction: i32| {
        gpui::div()
            .id(id)
            .size(px(theme::ACTION_SIZE))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .when(has_results, |el| {
                el.cursor_pointer()
                    .hover(|style| style.bg(theme::row_hover()))
            })
            .text_color(if has_results {
                theme::text_secondary()
            } else {
                theme::skeleton()
            })
            .aria_label(label)
            .tooltip(move |window, cx| Tooltip::new(label).build(window, cx))
            .on_click(cx.listener(move |this, _, window, cx| {
                if !this.conversation_search_hits.is_empty() {
                    this.navigate_conversation_search(direction, window, cx);
                }
            }))
            .child(Icon::new(icon).size(px(17.0)))
    };

    gpui::div()
        .h(px(52.0))
        .flex_shrink_0()
        .px(px(14.0))
        .flex()
        .items_center()
        .gap(px(6.0))
        .border_b_1()
        .border_color(theme::border())
        .bg(theme::surface())
        .child(
            gpui::div()
                .h(px(38.0))
                .flex_1()
                .min_w(px(120.0))
                .rounded(px(theme::RADIUS_MD))
                .bg(theme::surface_elevated())
                .px(px(4.0))
                .flex()
                .items_center()
                .child(
                    Input::new(&this.conversation_search_input)
                        .appearance(false)
                        .bordered(false)
                        .focus_bordered(false)
                        .prefix(Icon::new(IconName::Search).size(px(16.0)))
                        .text_size(px(theme::TEXT_PREVIEW)),
                ),
        )
        .child(
            gpui::div()
                .min_w(px(72.0))
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(if this.conversation_search_error.is_some() {
                    theme::danger()
                } else {
                    theme::text_secondary()
                })
                .child(status),
        )
        .child(nav_button(
            "conversation-search-previous",
            IconName::ChevronUp,
            "Previous result",
            -1,
        ))
        .child(nav_button(
            "conversation-search-next",
            IconName::ChevronDown,
            "Next result",
            1,
        ))
        .child(
            gpui::div()
                .id("close-conversation-search")
                .cursor_pointer()
                .size(px(theme::ACTION_SIZE))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(|style| style.bg(theme::row_hover()))
                .text_color(theme::text_secondary())
                .aria_label("Close search")
                .tooltip(|window, cx| Tooltip::new("Close search").build(window, cx))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.close_conversation_search(cx);
                }))
                .child(Icon::new(IconName::Close).size(px(17.0))),
        )
}

fn timeline(
    this: &mut MainWindow,
    _window: &mut gpui::Window,
    cx: &mut Context<MainWindow>,
) -> gpui::Stateful<gpui::Div> {
    let items_len = this.messages.items.len();
    let pending_new_messages = this.pending_new_messages;
    if this.msg_scroll.item_count() != items_len {
        this.msg_scroll.reset(items_len);
    }

    // Load older history when the user approaches the top of the window.
    if this.messages.has_more_older
        && !this.messages.loading_older
        && !this.messages.loading
        && this.first_visible <= LOAD_OLDER_THRESHOLD
        && items_len > 0
    {
        this.load_older_history(cx);
    }
    if this.messages.has_more_newer
        && !this.messages.loading_newer
        && !this.messages.loading
        && this.near_bottom
        && items_len > 0
    {
        this.load_newer_history(cx);
    }

    let view = cx.entity().clone();
    gpui::div()
        .id("timeline")
        .flex_1()
        .min_h(px(0.0))
        .relative()
        .child(if this.messages.loading {
            gpui::div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::text_secondary())
                .child("Loading messages…")
                .into_any_element()
        } else if let Some(err) = &this.messages.error {
            gpui::div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::danger())
                .child(err.clone())
                .into_any_element()
        } else {
            list(this.msg_scroll.clone(), move |ix, _window, cx| {
                view.update(cx, |this, cx| timeline_row(this, ix, cx))
            })
            .with_sizing_behavior(ListSizingBehavior::Auto)
            .size_full()
            .into_any_element()
        })
        .when(pending_new_messages > 0, |timeline| {
            timeline.child(
                gpui::div()
                    .id("jump-to-newest")
                    .absolute()
                    .right_4()
                    .bottom_4()
                    .cursor_pointer()
                    .rounded_full()
                    .px(px(14.0))
                    .py(px(8.0))
                    .bg(theme::accent())
                    .text_color(theme::text_on_accent())
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_size(px(theme::TEXT_SIZE_SM))
                    .hover(|style| style.bg(theme::accent_text()))
                    .on_click(cx.listener(|this, _, _, cx| this.jump_to_newest_messages(cx)))
                    .child(if pending_new_messages == 1 {
                        "1 new message".to_string()
                    } else {
                        format!("{pending_new_messages} new messages")
                    }),
            )
        })
}

fn timeline_row(
    this: &mut MainWindow,
    ix: usize,
    cx: &mut Context<MainWindow>,
) -> gpui::AnyElement {
    match this.messages.items.get(ix) {
        Some(TimelineItem::Date(label)) => {
            let label = label.clone();
            gpui::div()
                .w_full()
                .flex()
                .justify_center()
                .py(px(8.0))
                .child(
                    gpui::div()
                        .rounded(px(theme::RADIUS_SM))
                        .px(px(10.0))
                        .py(px(3.0))
                        .bg(theme::surface())
                        .text_size(px(theme::TEXT_SIZE_SM))
                        .text_color(theme::text_secondary())
                        .child(label),
                )
                .into_any_element()
        }
        Some(TimelineItem::Message(row_ix)) => {
            let row_ix = *row_ix;
            let Some(row) = this.messages.rows.get(row_ix).cloned() else {
                return gpui::div().into_any_element();
            };
            let group_start = ix.checked_sub(1).is_none_or(|previous_ix| {
                match this.messages.items.get(previous_ix) {
                    Some(TimelineItem::Message(previous_row_ix)) => this
                        .messages
                        .rows
                        .get(*previous_row_ix)
                        .is_none_or(|previous| !messages_share_visual_group(previous, &row)),
                    _ => true,
                }
            });
            let highlighted = this.messages.highlighted.as_ref() == Some(&row.id);
            let media_state = media_descriptor(&row.kind).and_then(|media| {
                this.media_downloads
                    .get(&(row.chat.clone(), media.id.clone()))
                    .cloned()
            });
            let thumb_state = media_descriptor(&row.kind).and_then(|media| {
                this.media_thumbs
                    .get(&(row.chat.clone(), media.id.clone()))
                    .cloned()
            });
            let anim_state = media_descriptor(&row.kind).and_then(|media| {
                this.sticker_anims
                    .get(&(row.chat.clone(), media.id.clone()))
                    .cloned()
            });
            let pending_sticker_anim =
                match (&row.kind, media_state.as_ref(), media_descriptor(&row.kind)) {
                    (
                        wasabi_domain::MessageKind::Sticker { animated: true, .. },
                        Some(crate::views::root::MediaDownloadUi::Ready(path)),
                        Some(media),
                    ) if wasabi_media::play_animated_sticker(
                        true,
                        true,
                        this.settings.reduce_motion,
                    ) =>
                    {
                        Some((row.chat.clone(), media.id.clone(), path.clone()))
                    }
                    _ => None,
                };
            let retrying = this
                .retrying_messages
                .contains(&(row.chat.as_str().to_string(), row.id.as_str().to_string()));
            let poll_key = (row.chat.as_str().to_string(), row.id.as_str().to_string());
            let poll_selection = this
                .poll_selections
                .get(&poll_key)
                .cloned()
                .unwrap_or_default();
            let poll_voting = this.poll_voting.contains(&poll_key);
            let audio_playback = audio_playback_view(this, &row);
            let text_scale = this.settings.text_scale;
            let reduce_motion = this.settings.reduce_motion;
            if let Some((chat, media, path)) = pending_sticker_anim {
                this.request_sticker_animation((chat, media), path, cx);
            }
            bubble(
                row,
                row_ix,
                text_scale,
                BubbleRenderState {
                    group_start,
                    highlighted,
                    media_state,
                    thumb_state,
                    anim_state,
                    reduce_motion,
                    retrying,
                    poll_selection,
                    poll_voting,
                    audio_playback,
                },
                cx,
            )
            .into_any_element()
        }
        None => gpui::div().into_any_element(),
    }
}

struct BubbleRenderState {
    group_start: bool,
    highlighted: bool,
    media_state: Option<crate::views::root::MediaDownloadUi>,
    thumb_state: Option<crate::views::root::MediaThumbUi>,
    anim_state: Option<crate::views::root::StickerAnimUi>,
    reduce_motion: bool,
    retrying: bool,
    poll_selection: std::collections::HashSet<String>,
    poll_voting: bool,
    audio_playback: Option<super::voice::PlaybackView>,
}

fn bubble(
    row: wasabi_domain::MessageRow,
    row_index: usize,
    text_scale: u16,
    state: BubbleRenderState,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    use wasabi_domain::{MessageDirection, MessageKind};

    let BubbleRenderState {
        group_start,
        highlighted,
        media_state,
        thumb_state,
        anim_state,
        reduce_motion,
        retrying,
        poll_selection,
        poll_voting,
        audio_playback,
    } = state;

    let outgoing = row.direction == MessageDirection::Outgoing;

    if matches!(row.kind, MessageKind::System { .. }) {
        return gpui::div()
            .w_full()
            .flex()
            .justify_center()
            .py(px(6.0))
            .child(
                gpui::div()
                    .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                    .text_color(theme::text_secondary())
                    .child(messages::body_text(&row)),
            );
    }

    let (bubble_bg, text_color) = if outgoing {
        (theme::bubble_out(), theme::text_primary())
    } else {
        (theme::bubble_in(), theme::text_primary())
    };

    let show_sender = group_start && messages::sender_is_group_member(&row);
    let sender_label = messages::sender_display(&row);
    let sender_color = theme::sender_color(&sender_label);

    let edited = if row.edited_at_ms.is_some() {
        "edited · "
    } else {
        ""
    };
    let meta_time = format!("{edited}{}", messages::relative_time(row.timestamp_ms));
    let inline_meta = !row.revoked && matches!(&row.kind, MessageKind::Text { .. });

    let mut content = gpui::div().min_w(px(0.0)).flex().flex_col().gap(px(2.0));
    if show_sender {
        content = content.child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(sender_color)
                .child(sender_label),
        );
    }
    if let Some(quoted) = row.quoted.clone() {
        content = content.child(quoted_message(quoted, row_index, text_scale, cx));
    }
    if row.revoked {
        content = content.child(
            gpui::div()
                .italic()
                .text_color(theme::text_secondary())
                .child("This message was deleted"),
        );
    } else if matches!(
        row.kind,
        MessageKind::Unavailable { .. } | MessageKind::Unknown
    ) {
        content = content.child(
            gpui::div()
                .flex()
                .items_center()
                .gap(px(7.0))
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::canvas())
                .px(px(9.0))
                .py(px(7.0))
                .text_color(theme::text_secondary())
                .child(Icon::new(IconName::Info).size(px(16.0)))
                .child(
                    gpui::div()
                        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                        .child(messages::body_text(&row)),
                ),
        );
    } else if let Some(media) = media_content(
        &row,
        text_scale,
        media_state,
        thumb_state,
        anim_state,
        reduce_motion,
        audio_playback,
        cx,
    ) {
        content = content.child(media);
    } else if let Some(card) = location_contact_card(&row, row_index, text_scale, cx) {
        content = content.child(card);
    } else if let Some(card) = poll_card(
        &row,
        row_index,
        text_scale,
        &poll_selection,
        poll_voting,
        cx,
    ) {
        content = content.child(card);
    } else if let Some(card) = interactive_card(&row, row_index, text_scale, cx) {
        content = content.child(card);
    } else if inline_meta {
        let meta_reserve = if outgoing { 58.0 } else { 42.0 }
            + if row.edited_at_ms.is_some() {
                34.0
            } else {
                0.0
            };
        content = content.child(
            gpui::div()
                .relative()
                .min_w(px(0.0))
                .child(
                    gpui::div()
                        .min_w(px(0.0))
                        .pr(px(meta_reserve))
                        .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                        .text_color(text_color)
                        .child(messages::body_text(&row)),
                )
                .child(
                    message_meta(&row, row_index, text_scale, retrying, meta_time.clone(), cx)
                        .absolute()
                        .right(px(0.0))
                        .bottom(px(0.0)),
                ),
        );
    } else {
        content = content.child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                .text_color(text_color)
                .child(messages::body_text(&row)),
        );
    }
    if !inline_meta {
        content = content.child(message_meta(
            &row, row_index, text_scale, retrying, meta_time, cx,
        ));
    }

    let alignment = if outgoing {
        gpui::div().flex().justify_end()
    } else {
        gpui::div().flex().justify_start()
    };

    let bubble_group = format!("message-bubble-{row_index}");
    let bubble = gpui::div()
        .group(bubble_group.clone())
        .relative()
        .min_w(px(0.0))
        .max_w(px(theme::BUBBLE_MAX_W))
        .rounded(px(theme::RADIUS_SM))
        .when(group_start && outgoing, |el| el.rounded_tr(px(0.0)))
        .when(group_start && !outgoing, |el| el.rounded_tl(px(0.0)))
        .px(px(9.0))
        .pt(px(6.0))
        .pb(px(7.0))
        .shadow(theme::bubble_shadow())
        .when(highlighted, |el| {
            el.border_1().border_color(theme::accent())
        })
        .bg(bubble_bg)
        .child(content)
        .child(message_actions_button(&row, row_index, bubble_group, cx));

    alignment
        .w_full()
        .px(px(24.0))
        .pt(px(if group_start { 3.0 } else { 1.0 }))
        .pb(px(if row.reactions.is_empty() { 1.0 } else { 6.0 }))
        .child(
            gpui::div()
                .flex()
                .flex_col()
                .when(outgoing, |el| el.items_end())
                .when(!outgoing, |el| el.items_start())
                .child(bubble)
                .when(!row.reactions.is_empty(), |el| {
                    el.child(
                        reaction_chips(
                            row.id.clone(),
                            row_index,
                            row.reactions.clone(),
                            text_scale,
                            cx,
                        )
                        .mt(px(-4.0)),
                    )
                }),
        )
}

fn message_meta(
    row: &wasabi_domain::MessageRow,
    row_index: usize,
    text_scale: u16,
    retrying: bool,
    time: String,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let outgoing = row.direction == wasabi_domain::MessageDirection::Outgoing;
    let status = row.status;
    gpui::div()
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(3.0))
        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
        .text_color(theme::text_secondary())
        .when(
            outgoing && status == wasabi_domain::MessageStatus::Failed,
            |meta| {
                let message = row.id.clone();
                meta.child(
                    gpui::div()
                        .id(("retry-message", row_index))
                        .cursor_pointer()
                        .rounded(px(theme::RADIUS_SM))
                        .px(px(5.0))
                        .py(px(1.0))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme::danger())
                        .hover(|style| style.bg(theme::row_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.retry_message(message.clone(), cx)
                        }))
                        .child(if retrying { "Retrying…" } else { "Retry" }),
                )
            },
        )
        .child(time)
        .when(outgoing, |meta| {
            let ticks = gpui::div()
                .text_color(messages::status_color(status))
                .child(messages::status_glyph(status));
            if messages::receipt_details_clickable(row) {
                let message = row.id.clone();
                meta.child(
                    ticks
                        .id(("receipt-details", row_index))
                        .cursor_pointer()
                        .rounded(px(theme::RADIUS_SM))
                        .hover(|style| style.bg(theme::row_hover()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_receipt_details(message.clone(), cx)
                        })),
                )
            } else {
                meta.child(ticks)
            }
        })
}

fn messages_share_visual_group(
    previous: &wasabi_domain::MessageRow,
    current: &wasabi_domain::MessageRow,
) -> bool {
    use wasabi_domain::MessageKind;

    if matches!(&previous.kind, MessageKind::System { .. })
        || matches!(&current.kind, MessageKind::System { .. })
    {
        return false;
    }
    let gap = current.timestamp_ms.saturating_sub(previous.timestamp_ms);
    (0..=MESSAGE_GROUP_WINDOW_MS).contains(&gap)
        && previous.direction == current.direction
        && previous.sender.bare == current.sender.bare
}

fn reaction_chips(
    message: wasabi_domain::MessageId,
    row_index: usize,
    reactions: Vec<wasabi_domain::ReactionSummary>,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    gpui::div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(4.0))
        .pt(px(3.0))
        .children(
            reactions
                .into_iter()
                .enumerate()
                .map(|(reaction_index, reaction)| {
                    let selected = reaction.reacted_by_me;
                    let target = message.clone();
                    gpui::div()
                        .id(("reaction-chip", row_index * 32 + reaction_index))
                        .cursor_pointer()
                        .h(px(26.0))
                        .flex()
                        .items_center()
                        .rounded_full()
                        .border_1()
                        .border_color(if selected {
                            theme::accent()
                        } else {
                            theme::wallpaper()
                        })
                        .bg(if selected {
                            theme::bubble_out()
                        } else {
                            theme::surface_elevated()
                        })
                        .shadow(theme::bubble_shadow())
                        .px(px(7.0))
                        .py(px(2.0))
                        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                        .text_color(theme::text_primary())
                        .hover(|style| style.border_color(theme::accent()))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.open_reaction_details(target.clone(), cx)
                        }))
                        .child(format!("{} {}", reaction.emoji, reaction.count))
                }),
        )
}

fn quoted_message(
    quoted: wasabi_domain::QuotedMessage,
    row_index: usize,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> gpui::Stateful<gpui::Div> {
    let message = quoted.id.clone();
    gpui::div()
        .id(("quoted-message", row_index))
        .cursor_pointer()
        .rounded(px(theme::RADIUS_SM))
        .border_l_2()
        .border_color(theme::accent())
        .bg(theme::bubble_overlay())
        .px(px(8.0))
        .py(px(5.0))
        .mb(px(3.0))
        .flex()
        .flex_col()
        .hover(|style| style.bg(theme::chip_idle()))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.reveal_quoted_message(message.clone(), window, cx)
        }))
        .child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(
                    quoted
                        .sender
                        .unwrap_or_else(|| "Original message".to_string()),
                ),
        )
        .child(
            gpui::div()
                .max_h(px(38.0))
                .overflow_hidden()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .text_color(theme::text_secondary())
                .child(quoted.preview),
        )
}

fn audio_playback_view(
    this: &MainWindow,
    row: &wasabi_domain::MessageRow,
) -> Option<super::voice::PlaybackView> {
    let wasabi_domain::MessageKind::Audio { media, .. } = &row.kind else {
        return None;
    };
    Some(
        this.voice_playback
            .view(&row.chat, &media.id)
            .unwrap_or_else(|| super::voice::PlaybackView {
                playing: false,
                progress: 0.0,
                position_seconds: 0,
                duration_seconds: media.duration_seconds.unwrap_or(0),
            }),
    )
}

fn media_content(
    row: &wasabi_domain::MessageRow,
    text_scale: u16,
    download_state: Option<crate::views::root::MediaDownloadUi>,
    thumb_state: Option<crate::views::root::MediaThumbUi>,
    anim_state: Option<crate::views::root::StickerAnimUi>,
    reduce_motion: bool,
    audio_playback: Option<super::voice::PlaybackView>,
    cx: &mut Context<MainWindow>,
) -> Option<gpui::AnyElement> {
    use wasabi_domain::{MediaAvailability, MessageKind};

    let (title, caption, descriptor, visual, icon) = match &row.kind {
        MessageKind::Image { caption, media } => (
            "Photo".to_string(),
            caption.clone(),
            media,
            true,
            IconName::GalleryVerticalEnd,
        ),
        MessageKind::Video {
            caption,
            video_note,
            media,
        } => (
            if *video_note { "Video note" } else { "Video" }.to_string(),
            caption.clone(),
            media,
            true,
            IconName::GalleryVerticalEnd,
        ),
        MessageKind::Audio {
            voice_note, media, ..
        } => (
            if *voice_note {
                "Voice message"
            } else {
                "Audio"
            }
            .to_string(),
            None,
            media,
            false,
            IconName::File,
        ),
        MessageKind::Document { media } => (
            media
                .file_name
                .clone()
                .unwrap_or_else(|| "Document".to_string()),
            None,
            media,
            false,
            IconName::File,
        ),
        MessageKind::Sticker {
            animated, media, ..
        } => (
            if *animated {
                "Animated sticker"
            } else {
                "Sticker"
            }
            .to_string(),
            None,
            media,
            true,
            IconName::GalleryVerticalEnd,
        ),
        _ => return None,
    };

    let metadata = media_metadata(descriptor);
    let unavailable = descriptor.availability == MediaAvailability::Unavailable;
    let is_audio = matches!(row.kind, MessageKind::Audio { .. });
    let (transfer_label, can_download, cached_path) = if unavailable {
        ("Media unavailable", false, None)
    } else {
        match download_state.as_ref() {
            Some(crate::views::root::MediaDownloadUi::Downloading) => ("Downloading…", false, None),
            Some(crate::views::root::MediaDownloadUi::Ready(path)) => {
                ("Downloaded to secure cache", false, Some(path.clone()))
            }
            Some(crate::views::root::MediaDownloadUi::Failed) => {
                ("Download failed · click to retry", true, None)
            }
            None => ("Click to download", true, None),
        }
    };
    let cached_ready = cached_path.is_some();
    let play_animation = matches!(&row.kind, MessageKind::Sticker { animated: true, .. })
        && wasabi_media::play_animated_sticker(true, cached_ready, reduce_motion);
    let animation_frame = if play_animation {
        match anim_state.as_ref() {
            Some(crate::views::root::StickerAnimUi::Ready { frames, started }) => {
                Some(current_sticker_frame(frames, *started))
            }
            Some(crate::views::root::StickerAnimUi::Failed) => None,
            _ => None,
        }
    } else {
        None
    };
    if is_audio
        && let Some(path) = cached_path.as_ref()
        && classify_cached_media(path) == CachedMediaAccess::Available
        && let Some(playback) = audio_playback
    {
        return Some(
            gpui::div()
                .id(("media-card", row.seq.0 as usize))
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .child(super::voice::player(
                    row,
                    path.clone(),
                    playback,
                    text_scale,
                    cx,
                ))
                .child(cached_media_actions(row, path.clone(), text_scale, cx))
                .into_any_element(),
        );
    }
    let thumb_path = match (
        paints_downloaded_image_thumbnail(&row.kind),
        download_state.as_ref(),
        thumb_state.as_ref(),
    ) {
        (
            true,
            Some(crate::views::root::MediaDownloadUi::Ready(_)),
            Some(crate::views::root::MediaThumbUi::Ready(path)),
        ) => Some(path.clone()),
        _ => None,
    };
    let body = if let Some(image) = animation_frame {
        gpui::div()
            .h(px(150.0))
            .w_full()
            .min_w(px(240.0))
            .rounded(px(theme::RADIUS_SM))
            .overflow_hidden()
            .bg(theme::canvas())
            .child(
                gpui::img(image)
                    .id(("animated-sticker", row.seq.0 as usize))
                    .h(px(150.0))
                    .w_full()
                    .object_fit(ObjectFit::Contain),
            )
    } else if let Some(path) = thumb_path {
        let fallback_title = title.clone();
        let fallback_label = transfer_label.to_string();
        gpui::div()
            .h(px(150.0))
            .w_full()
            .min_w(px(240.0))
            .rounded(px(theme::RADIUS_SM))
            .overflow_hidden()
            .bg(theme::canvas())
            .child(
                gpui::img(path)
                    .h(px(150.0))
                    .w_full()
                    .object_fit(ObjectFit::Contain)
                    .with_fallback(move || {
                        visual_media_placeholder(
                            fallback_title.clone(),
                            fallback_label.clone(),
                            unavailable,
                            icon.clone(),
                            text_scale,
                        )
                        .into_any_element()
                    }),
            )
    } else if visual {
        visual_media_placeholder(
            title.clone(),
            transfer_label.to_string(),
            unavailable,
            icon,
            text_scale,
        )
    } else {
        gpui::div()
            .min_h(px(54.0))
            .w_full()
            .min_w(px(240.0))
            .rounded(px(theme::RADIUS_SM))
            .flex()
            .items_center()
            .gap(px(10.0))
            .px(px(10.0))
            .py(px(8.0))
            .bg(theme::canvas())
            .child(
                gpui::div()
                    .size(px(34.0))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(theme::row_selected())
                    .text_color(if unavailable {
                        theme::text_secondary()
                    } else {
                        theme::accent_text()
                    })
                    .child(
                        Icon::new(if unavailable { IconName::CircleX } else { icon })
                            .size(px(18.0)),
                    ),
            )
            .child(
                gpui::div()
                    .flex_1()
                    .min_w(px(0.0))
                    .flex()
                    .flex_col()
                    .child(
                        gpui::div()
                            .truncate()
                            .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme::text_primary())
                            .child(if unavailable {
                                transfer_label.to_string()
                            } else {
                                title.clone()
                            }),
                    )
                    .child(
                        gpui::div()
                            .truncate()
                            .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                            .text_color(theme::text_secondary())
                            .child(if metadata.is_empty() {
                                transfer_label.to_string()
                            } else {
                                format!("{transfer_label} · {metadata}")
                            }),
                    ),
            )
    };

    let card = gpui::div()
        .flex()
        .flex_col()
        .gap(px(5.0))
        .child(body)
        .when(visual && !metadata.is_empty(), |el| {
            el.child(
                gpui::div()
                    .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                    .text_color(theme::text_secondary())
                    .child(metadata),
            )
        })
        .when_some(caption, |el, caption| {
            el.child(
                gpui::div()
                    .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                    .text_color(theme::text_primary())
                    .child(caption),
            )
        })
        .when_some(cached_path, |el, path| {
            el.child(cached_media_actions(row, path, text_scale, cx))
        });
    let chat = row.chat.clone();
    let media = descriptor.id.clone();
    let paint_thumb = paints_downloaded_image_thumbnail(&row.kind);
    let open_viewer = cached_ready && crate::views::media_viewer::is_lightbox_kind(&row.kind);
    let open_id = row.id.clone();
    let mut interactive = gpui::div()
        .id(("media-card", row.seq.0 as usize))
        .rounded(px(theme::RADIUS_SM))
        .child(card);
    if can_download {
        interactive = interactive
            .cursor_pointer()
            .hover(|style| style.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.download_media(chat.clone(), media.clone(), paint_thumb, cx)
            }));
    } else if open_viewer {
        interactive = interactive
            .cursor_pointer()
            .hover(|style| style.bg(theme::row_hover()))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.open_media_viewer(open_id.clone(), window, cx)
            }));
    }
    Some(interactive.into_any_element())
}

fn current_sticker_frame(
    frames: &[(std::sync::Arc<gpui::Image>, std::time::Duration)],
    started: std::time::Instant,
) -> std::sync::Arc<gpui::Image> {
    let total: u128 = frames.iter().map(|(_, delay)| delay.as_millis()).sum();
    if total == 0 {
        return std::sync::Arc::clone(&frames[0].0);
    }
    let mut remain = started.elapsed().as_millis() % total;
    for (image, delay) in frames {
        let ms = delay.as_millis();
        if remain < ms {
            return std::sync::Arc::clone(image);
        }
        remain -= ms;
    }
    std::sync::Arc::clone(&frames[0].0)
}

fn paints_downloaded_image_thumbnail(kind: &wasabi_domain::MessageKind) -> bool {
    matches!(
        kind,
        wasabi_domain::MessageKind::Image { .. } | wasabi_domain::MessageKind::Sticker { .. }
    )
}

fn cached_media_actions(
    row: &wasabi_domain::MessageRow,
    path: PathBuf,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let Some(media) = media_descriptor(&row.kind).map(|media| media.id.clone()) else {
        return gpui::div();
    };
    let seq = row.seq.0 as usize;
    let suggested = suggested_save_name(&row.kind, Some(path.as_path()));
    let save_chat = row.chat.clone();
    let save_media = media.clone();
    let reveal_chat = row.chat.clone();
    gpui::div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(6.0))
        .child(
            cached_media_action_chip(("save-cached-media", seq), "Save as…", text_scale).on_click(
                cx.listener(move |this, _, _, cx| {
                    this.save_downloaded_media(
                        save_chat.clone(),
                        save_media.clone(),
                        suggested.clone(),
                        cx,
                    )
                }),
            ),
        )
        .child(
            cached_media_action_chip(("reveal-cached-media", seq), "Reveal in Files", text_scale)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.reveal_downloaded_media(reveal_chat.clone(), media.clone(), cx)
                })),
        )
}

fn cached_media_action_chip(
    id: (&'static str, usize),
    label: &'static str,
    text_scale: u16,
) -> gpui::Stateful<gpui::Div> {
    gpui::div()
        .id(id)
        .cursor_pointer()
        .rounded(px(theme::RADIUS_SM))
        .border_1()
        .border_color(theme::border())
        .px(px(6.0))
        .py(px(2.0))
        .bg(theme::surface())
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
        .text_color(theme::accent_text())
        .hover(|style| style.bg(theme::chip_idle()))
        .child(label)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CachedMediaAccess {
    Available,
    Missing,
}

pub(crate) fn classify_cached_media(path: &Path) -> CachedMediaAccess {
    if path.is_file() {
        CachedMediaAccess::Available
    } else {
        CachedMediaAccess::Missing
    }
}

pub(crate) fn suggested_save_name(
    kind: &wasabi_domain::MessageKind,
    cache_path: Option<&Path>,
) -> String {
    if let Some(file_name) = media_descriptor(kind)
        .and_then(|media| media.file_name.as_deref())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .and_then(safe_save_file_name)
    {
        return file_name;
    }
    if let Some(name) = kind_default_save_name(kind) {
        return name;
    }
    cache_path
        .and_then(|path| path.file_name())
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("media.bin")
        .to_string()
}

fn safe_save_file_name(name: &str) -> Option<String> {
    let base = Path::new(name)
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != "." && *name != "..")?;
    if base
        .chars()
        .any(|ch| ch.is_control() || ch == '/' || ch == '\\' || ch == '\0')
    {
        return None;
    }
    Some(base.to_string())
}

fn kind_default_save_name(kind: &wasabi_domain::MessageKind) -> Option<String> {
    let mime = media_descriptor(kind).and_then(|media| media.mime_type.as_deref());
    let ext = extension_for_media(kind, mime);
    Some(match kind {
        wasabi_domain::MessageKind::Image { .. } => format!("photo.{ext}"),
        wasabi_domain::MessageKind::Video { .. } => format!("video.{ext}"),
        wasabi_domain::MessageKind::Audio { .. } => format!("audio.{ext}"),
        wasabi_domain::MessageKind::Sticker { .. } => format!("sticker.{ext}"),
        wasabi_domain::MessageKind::Document { .. } => format!("document.{ext}"),
        _ => return None,
    })
}

fn extension_for_media(kind: &wasabi_domain::MessageKind, mime: Option<&str>) -> &'static str {
    if let Some(ext) = mime.and_then(mime_extension) {
        return ext;
    }
    match kind {
        wasabi_domain::MessageKind::Image { .. } => "jpg",
        wasabi_domain::MessageKind::Video { .. } => "mp4",
        wasabi_domain::MessageKind::Audio { .. } => "ogg",
        wasabi_domain::MessageKind::Sticker { .. } => "webp",
        wasabi_domain::MessageKind::Document { .. } => "bin",
        _ => "bin",
    }
}

fn mime_extension(mime: &str) -> Option<&'static str> {
    let mime = mime.split(';').next()?.trim().to_ascii_lowercase();
    Some(match mime.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/3gpp" => "3gp",
        "audio/ogg" | "audio/opus" => "ogg",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" | "audio/aac" | "audio/x-m4a" => "m4a",
        "audio/wav" | "audio/x-wav" | "audio/wave" => "wav",
        "audio/amr" => "amr",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "text/plain" => "txt",
        _ => return None,
    })
}

fn visual_media_placeholder(
    title: String,
    transfer_label: String,
    unavailable: bool,
    icon: IconName,
    text_scale: u16,
) -> gpui::Div {
    gpui::div()
        .h(px(150.0))
        .w_full()
        .min_w(px(240.0))
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(7.0))
        .bg(theme::canvas())
        .text_color(if unavailable {
            theme::text_secondary()
        } else {
            theme::accent_text()
        })
        .child(Icon::new(if unavailable { IconName::CircleX } else { icon }).size(px(28.0)))
        .child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .font_weight(gpui::FontWeight::MEDIUM)
                .child(if unavailable {
                    transfer_label.clone()
                } else {
                    title
                }),
        )
        .child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .text_color(theme::text_secondary())
                .child(transfer_label),
        )
}

fn location_contact_card(
    row: &wasabi_domain::MessageRow,
    row_index: usize,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> Option<gpui::AnyElement> {
    match &row.kind {
        wasabi_domain::MessageKind::Location {
            name,
            address,
            latitude,
            longitude,
            live,
        } => {
            let title = match name
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty())
            {
                Some(name) => name.to_string(),
                None => {
                    if *live {
                        "Live location".to_string()
                    } else {
                        "Location".to_string()
                    }
                }
            };
            let kind_label = if *live { "Live location" } else { "Location" };
            let coords = match (latitude.as_deref(), longitude.as_deref()) {
                (Some(latitude), Some(longitude)) => Some(format!("{latitude}, {longitude}")),
                _ => None,
            };
            let map_url = maps_url(latitude.as_deref(), longitude.as_deref());
            let mut card = shared_info_card(
                IconName::Map,
                title,
                text_scale,
                [
                    (*live && name.as_ref().is_some_and(|name| !name.trim().is_empty()))
                        .then(|| kind_label.to_string()),
                    address
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string),
                    coords,
                ]
                .into_iter()
                .flatten(),
            );
            if let Some(url) = map_url {
                card = card.child(
                    gpui::div()
                        .id(("open-map", row_index))
                        .cursor_pointer()
                        .pt(px(2.0))
                        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::accent_text())
                        .hover(|style| style.text_color(theme::accent()))
                        .on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)))
                        .child("Open map"),
                );
            }
            Some(card.into_any_element())
        }
        wasabi_domain::MessageKind::Contact {
            display_name,
            contacts,
        } => Some(
            shared_info_card(
                IconName::User,
                display_name.clone(),
                text_scale,
                [Some(messages::contact_count_label(*contacts))]
                    .into_iter()
                    .flatten(),
            )
            .into_any_element(),
        ),
        _ => None,
    }
}

fn poll_card(
    row: &wasabi_domain::MessageRow,
    row_index: usize,
    text_scale: u16,
    selected: &std::collections::HashSet<String>,
    voting: bool,
    cx: &mut Context<MainWindow>,
) -> Option<gpui::AnyElement> {
    let wasabi_domain::MessageKind::Poll {
        name,
        options,
        selectable_count,
        quiz,
    } = &row.kind
    else {
        return None;
    };
    let title = messages::poll_body_text(name, *quiz);
    let mut card = gpui::div()
        .min_w(px(250.0))
        .w_full()
        .rounded(px(theme::RADIUS_SM))
        .bg(theme::canvas())
        .px(px(10.0))
        .py(px(9.0))
        .flex()
        .flex_col()
        .gap(px(7.0))
        .child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        );
    if *quiz {
        card = card.child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .text_color(theme::text_secondary())
                .child(messages::poll_kind_label(true)),
        );
    }
    if *selectable_count > 1 {
        card = card.child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .text_color(theme::text_secondary())
                .child(format!("Select up to {selectable_count}")),
        );
    }
    if options.is_empty() {
        card = card.child(
            gpui::div()
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .text_color(theme::text_secondary())
                .child("Options unavailable"),
        );
    }
    for (index, option) in options.iter().enumerate() {
        let is_selected = selected.contains(option);
        let chat = row.chat.clone();
        let message = row.id.clone();
        let option_value = option.clone();
        let count = *selectable_count;
        card = card.child(
            gpui::div()
                .id(("poll-option", row_index * 32 + index))
                .min_h(px(34.0))
                .px(px(7.0))
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .items_center()
                .gap(px(8.0))
                .when(!voting, |el| {
                    el.cursor_pointer()
                        .hover(|style| style.bg(theme::row_hover()))
                })
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.toggle_poll_option(&chat, &message, option_value.clone(), count, cx);
                }))
                .child(
                    gpui::div()
                        .size(px(18.0))
                        .rounded(px(if count <= 1 { 9.0 } else { 4.0 }))
                        .border_1()
                        .border_color(if is_selected {
                            theme::accent()
                        } else {
                            theme::border()
                        })
                        .when(is_selected, |el| {
                            el.bg(theme::accent())
                                .text_color(theme::text_on_accent())
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(Icon::new(IconName::Check).size(px(12.0)))
                        }),
                )
                .child(
                    gpui::div()
                        .flex_1()
                        .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                        .text_color(theme::text_primary())
                        .child(option.clone()),
                ),
        );
    }
    if !options.is_empty() {
        let chat = row.chat.clone();
        let message = row.id.clone();
        let can_vote = !selected.is_empty() && !voting;
        card = card.child(
            gpui::div()
                .id(("submit-poll-vote", row_index))
                .mt(px(2.0))
                .h(px(34.0))
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .items_center()
                .justify_center()
                .when(can_vote, |el| {
                    el.cursor_pointer()
                        .bg(theme::accent())
                        .text_color(theme::text_on_accent())
                        .hover(|style| style.opacity(0.9))
                })
                .when(!can_vote, |el| {
                    el.bg(theme::surface_elevated())
                        .text_color(theme::text_secondary())
                })
                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this
                        .poll_voting
                        .contains(&(chat.as_str().to_string(), message.as_str().to_string()))
                    {
                        this.submit_poll_vote(chat.clone(), message.clone(), cx);
                    }
                }))
                .child(if voting { "Voting…" } else { "Vote" }),
        );
    }
    Some(card.into_any_element())
}

fn interactive_card(
    row: &wasabi_domain::MessageRow,
    row_index: usize,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> Option<gpui::AnyElement> {
    match &row.kind {
        wasabi_domain::MessageKind::Interactive {
            kind,
            title,
            body,
            footer,
            list_button,
            buttons,
            sections,
        } => {
            let heading = messages::interactive_body_text(*kind, title.as_deref(), body.as_deref());
            let mut details = Vec::new();
            let kind_label = messages::interactive_kind_label(*kind);
            if heading != kind_label {
                details.push(kind_label.to_string());
            }
            if let Some(body) = body
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                && Some(body) != title.as_deref().map(str::trim)
                && body != heading
            {
                details.push(body.to_string());
            }
            if let Some(footer) = footer
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                details.push(footer.to_string());
            }
            let list_button = list_button
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty());
            for section in sections {
                if let Some(title) = section
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    details.push(title.to_string());
                }
            }
            if buttons.is_empty() && list_button.is_none() && details.is_empty() {
                details.push("Options unavailable".to_string());
            }
            let mut card = shared_info_card(IconName::Info, heading, text_scale, details);
            if !buttons.is_empty() || list_button.is_some() {
                card = card.child(interactive_buttons(
                    row,
                    row_index,
                    *kind,
                    buttons,
                    list_button,
                    text_scale,
                    cx,
                ));
            }
            if sections.iter().any(|section| !section.rows.is_empty()) {
                card = card.child(interactive_list_rows(
                    row, row_index, sections, text_scale, cx,
                ));
            }
            Some(card.into_any_element())
        }
        wasabi_domain::MessageKind::InteractiveReply {
            kind,
            label,
            detail,
        } => {
            let kind_label = match kind {
                wasabi_domain::InteractiveReplyKind::List => "List reply",
                wasabi_domain::InteractiveReplyKind::Template => "Template reply",
                wasabi_domain::InteractiveReplyKind::Flow => "Reply",
                wasabi_domain::InteractiveReplyKind::Button => "Button reply",
            };
            Some(
                shared_info_card(
                    IconName::Check,
                    label.clone(),
                    text_scale,
                    [
                        Some(kind_label.to_string()),
                        detail
                            .as_deref()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string),
                    ]
                    .into_iter()
                    .flatten(),
                )
                .into_any_element(),
            )
        }
        wasabi_domain::MessageKind::Event {
            name,
            description,
            canceled,
        } => {
            let title = if *canceled {
                format!("Cancelled · {name}")
            } else {
                name.clone()
            };
            Some(
                shared_info_card(
                    IconName::Info,
                    title,
                    text_scale,
                    [
                        (!*canceled).then(|| "Event".to_string()),
                        description
                            .as_deref()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(str::to_string),
                    ]
                    .into_iter()
                    .flatten(),
                )
                .into_any_element(),
            )
        }
        wasabi_domain::MessageKind::GroupInvite {
            group_name,
            caption,
        } => Some(
            shared_info_card(
                IconName::User,
                group_name.clone(),
                text_scale,
                [
                    Some("Group invite".to_string()),
                    caption
                        .as_deref()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(str::to_string),
                ]
                .into_iter()
                .flatten(),
            )
            .into_any_element(),
        ),
        _ => None,
    }
}

fn interactive_buttons(
    message: &wasabi_domain::MessageRow,
    row_index: usize,
    card_kind: wasabi_domain::InteractiveCardKind,
    buttons: &[wasabi_domain::InteractiveButton],
    list_button: Option<&str>,
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let mut chips: Vec<(String, wasabi_domain::InteractiveButtonKind, Option<String>)> = buttons
        .iter()
        .map(|button| (button.label.clone(), button.kind, button.action.clone()))
        .collect();
    if let Some(label) = list_button {
        chips.insert(
            0,
            (
                label.to_string(),
                wasabi_domain::InteractiveButtonKind::Other,
                None,
            ),
        );
    }
    let mut row = gpui::div()
        .w_full()
        .pt(px(6.0))
        .border_t_1()
        .border_color(theme::border())
        .flex()
        .flex_wrap()
        .gap(px(6.0));
    for (index, (label, kind, action)) in chips.into_iter().enumerate() {
        let actionable = matches!(
            (kind, action.as_deref()),
            (
                wasabi_domain::InteractiveButtonKind::Url
                    | wasabi_domain::InteractiveButtonKind::Call
                    | wasabi_domain::InteractiveButtonKind::Copy,
                Some(_)
            )
        ) || matches!(
            (kind, action.as_deref()),
            (wasabi_domain::InteractiveButtonKind::Reply, Some(_))
        );
        let mut chip = gpui::div()
            .id(("interactive-button", row_index * 16 + index))
            .px(px(10.0))
            .py(px(5.0))
            .rounded(px(theme::RADIUS_SM))
            .border_1()
            .border_color(theme::border())
            .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(if actionable {
                theme::accent_text()
            } else {
                theme::text_secondary()
            })
            .child(label.clone());
        if actionable {
            chip = chip
                .cursor_pointer()
                .hover(|style| style.bg(theme::row_hover()));
        }
        match (kind, action) {
            (wasabi_domain::InteractiveButtonKind::Url, Some(url))
            | (wasabi_domain::InteractiveButtonKind::Call, Some(url)) => {
                chip = chip.on_click(cx.listener(move |_, _, _, cx| cx.open_url(&url)));
            }
            (wasabi_domain::InteractiveButtonKind::Copy, Some(text)) => {
                chip = chip.on_click(cx.listener(move |_, _, _, cx| {
                    cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.clone()));
                }));
            }
            (wasabi_domain::InteractiveButtonKind::Reply, Some(action)) => {
                let chat = message.chat.clone();
                let message_id = message.id.clone();
                let reply_kind = match card_kind {
                    wasabi_domain::InteractiveCardKind::Template => {
                        wasabi_domain::InteractiveReplyKind::Template
                    }
                    wasabi_domain::InteractiveCardKind::Flow => {
                        wasabi_domain::InteractiveReplyKind::Flow
                    }
                    wasabi_domain::InteractiveCardKind::List => {
                        wasabi_domain::InteractiveReplyKind::List
                    }
                    wasabi_domain::InteractiveCardKind::Buttons => {
                        wasabi_domain::InteractiveReplyKind::Button
                    }
                };
                let label = label.clone();
                chip = chip.on_click(cx.listener(move |this, _, _, cx| {
                    this.send_interactive_reply(
                        chat.clone(),
                        message_id.clone(),
                        reply_kind,
                        label.clone(),
                        action.clone(),
                        cx,
                    )
                }));
            }
            _ => {}
        }
        row = row.child(chip);
    }
    row
}

fn interactive_list_rows(
    message: &wasabi_domain::MessageRow,
    row_index: usize,
    sections: &[wasabi_domain::InteractiveListSection],
    text_scale: u16,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let mut list = gpui::div()
        .w_full()
        .pt(px(6.0))
        .border_t_1()
        .border_color(theme::border())
        .flex()
        .flex_col()
        .gap(px(3.0));
    let mut index = 0;
    for section in sections {
        for option in &section.rows {
            let actionable = option.action.is_some();
            let chat = message.chat.clone();
            let message_id = message.id.clone();
            let label = option.title.clone();
            let action = option.action.clone();
            let mut item = gpui::div()
                .id(("interactive-list-row", row_index * 16 + index))
                .min_h(px(38.0))
                .px(px(8.0))
                .rounded(px(theme::RADIUS_SM))
                .flex()
                .items_center()
                .gap(px(8.0))
                .text_color(if actionable {
                    theme::accent_text()
                } else {
                    theme::text_secondary()
                })
                .child(
                    gpui::div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .child(
                            gpui::div()
                                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(option.title.clone()),
                        )
                        .children(option.description.clone().map(|description| {
                            gpui::div()
                                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                                .text_color(theme::text_secondary())
                                .child(description)
                        })),
                );
            if let Some(action) = action {
                item = item
                    .cursor_pointer()
                    .hover(|style| style.bg(theme::row_hover()))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.send_interactive_reply(
                            chat.clone(),
                            message_id.clone(),
                            wasabi_domain::InteractiveReplyKind::List,
                            label.clone(),
                            action.clone(),
                            cx,
                        )
                    }));
            }
            list = list.child(item);
            index += 1;
        }
    }
    list
}

fn shared_info_card(
    icon: IconName,
    title: String,
    text_scale: u16,
    details: impl IntoIterator<Item = String>,
) -> gpui::Div {
    let details = details.into_iter().collect::<Vec<_>>();
    gpui::div()
        .min_h(px(54.0))
        .w_full()
        .min_w(px(240.0))
        .rounded(px(theme::RADIUS_SM))
        .flex()
        .flex_col()
        .gap(px(6.0))
        .px(px(10.0))
        .py(px(8.0))
        .bg(theme::canvas())
        .child(
            gpui::div()
                .flex()
                .items_start()
                .gap(px(10.0))
                .child(
                    gpui::div()
                        .size(px(34.0))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(theme::row_selected())
                        .text_color(theme::accent_text())
                        .child(Icon::new(icon).size(px(18.0))),
                )
                .child(
                    gpui::div()
                        .flex_1()
                        .min_w(px(0.0))
                        .flex()
                        .flex_col()
                        .gap(px(1.0))
                        .child(
                            gpui::div()
                                .text_size(px(theme::scaled_text(theme::TEXT_SIZE, text_scale)))
                                .font_weight(gpui::FontWeight::MEDIUM)
                                .text_color(theme::text_primary())
                                .child(title),
                        )
                        .children(details.into_iter().map(|detail| {
                            gpui::div()
                                .text_size(px(theme::scaled_text(theme::TEXT_SIZE_SM, text_scale)))
                                .text_color(theme::text_secondary())
                                .child(detail)
                        })),
                ),
        )
}

fn maps_url(latitude: Option<&str>, longitude: Option<&str>) -> Option<String> {
    let latitude = latitude?.trim();
    let longitude = longitude?.trim();
    if latitude.is_empty() || longitude.is_empty() {
        return None;
    }
    Some(format!("https://maps.google.com/?q={latitude},{longitude}"))
}

pub(crate) fn media_descriptor(
    kind: &wasabi_domain::MessageKind,
) -> Option<&wasabi_domain::MediaDescriptor> {
    match kind {
        wasabi_domain::MessageKind::Image { media, .. }
        | wasabi_domain::MessageKind::Video { media, .. }
        | wasabi_domain::MessageKind::Audio { media, .. }
        | wasabi_domain::MessageKind::Document { media }
        | wasabi_domain::MessageKind::Sticker { media, .. } => Some(media),
        _ => None,
    }
}

fn media_metadata(media: &wasabi_domain::MediaDescriptor) -> String {
    let mut parts = Vec::with_capacity(3);
    if let Some(seconds) = media.duration_seconds {
        parts.push(format!("{}:{:02}", seconds / 60, seconds % 60));
    }
    if let (Some(width), Some(height)) = (media.width, media.height) {
        parts.push(format!("{width}×{height}"));
    }
    if let Some(bytes) = media.file_size {
        parts.push(format_bytes(bytes));
    }
    if let Some(mime) = media.mime_type.as_deref() {
        parts.push(mime.to_string());
    }
    parts.join(" · ")
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    let bytes = bytes as f64;
    if bytes >= MIB {
        format!("{:.1} MB", bytes / MIB)
    } else if bytes >= KIB {
        format!("{:.0} KB", bytes / KIB)
    } else {
        format!("{bytes:.0} B")
    }
}

fn message_actions_button(
    row: &wasabi_domain::MessageRow,
    row_index: usize,
    bubble_group: String,
    cx: &mut Context<MainWindow>,
) -> gpui::Stateful<gpui::Div> {
    let message = row.id.clone();
    gpui::div()
        .id(("message-actions", row_index))
        .focusable()
        .tab_stop(true)
        .role(Role::Button)
        .aria_label("Message actions and reactions")
        .absolute()
        .top(px(2.0))
        .right(px(2.0))
        .size(px(24.0))
        .rounded_full()
        .bg(theme::surface())
        .invisible()
        .group_hover(bubble_group, |style| style.visible())
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_color(theme::text_secondary())
        .focus_visible(|style| {
            style
                .visible()
                .bg(theme::row_hover())
                .border_1()
                .border_color(theme::accent())
        })
        .on_click(cx.listener(move |this, _, _, cx| this.open_message_actions(message.clone(), cx)))
        .child(Icon::new(IconName::Ellipsis).size(px(16.0)))
}

pub fn message_overlay(this: &mut MainWindow, cx: &mut Context<MainWindow>) -> gpui::AnyElement {
    let reduce_motion = this.settings.reduce_motion;
    let Some(overlay) = this.message_overlay.clone() else {
        return gpui::div().into_any_element();
    };
    if let crate::views::root::MessageOverlay::MediaViewer(message) = overlay {
        return crate::views::media_viewer::overlay(this, message, cx);
    }
    let card = match overlay {
        crate::views::root::MessageOverlay::Actions(message) => {
            message_action_sheet(this, message, cx)
        }
        crate::views::root::MessageOverlay::Confirm(action) => {
            message_delete_confirmation(this, action, cx)
        }
        crate::views::root::MessageOverlay::ConfirmChat(action) => {
            chat_action_confirmation(this, action, cx)
        }
        crate::views::root::MessageOverlay::EditGroupText(field) => {
            group_text_edit_card(this, field, cx)
        }
        crate::views::root::MessageOverlay::GroupMemberActions(target) => {
            group_member_action_sheet(target, cx)
        }
        crate::views::root::MessageOverlay::ConfirmGroupMember(action) => {
            group_member_confirmation(action, cx)
        }
        crate::views::root::MessageOverlay::ConfirmLeaveGroup(target) => {
            leave_group_confirmation(target, cx)
        }
        crate::views::root::MessageOverlay::ConfirmJoinRequest(action) => {
            join_request_confirmation(action, cx)
        }
        crate::views::root::MessageOverlay::ConfirmResetInviteLink(target) => {
            invite_link_reset_confirmation(target, cx)
        }
        crate::views::root::MessageOverlay::ConfirmContact(action) => {
            contact_action_confirmation(this, action, cx)
        }
        crate::views::root::MessageOverlay::Forward(target) => {
            return super::forward::overlay(this, &target, cx).into_any_element();
        }
        crate::views::root::MessageOverlay::ShareLocation => location_share_card(this, cx),
        crate::views::root::MessageOverlay::ReactionDetails { actors, .. } => {
            crate::views::message_details::reaction_overlay(actors, cx)
        }
        crate::views::root::MessageOverlay::ReceiptDetails { actors, .. } => {
            crate::views::message_details::receipt_overlay(actors, cx)
        }
        crate::views::root::MessageOverlay::MediaViewer(_) => unreachable!("handled above"),
    };
    let card = if reduce_motion {
        card.into_any_element()
    } else {
        card.with_animation(
            "message-overlay-entrance",
            Animation::new(Duration::from_millis(theme::MOTION_OVERLAY_MS))
                .with_easing(ease_out_quint()),
            |card, progress| card.opacity(0.72 + 0.28 * progress),
        )
        .into_any_element()
    };
    gpui::div()
        .absolute()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::scrim())
        .child(card)
        .into_any_element()
}

fn location_share_card(this: &mut MainWindow, cx: &mut Context<MainWindow>) -> gpui::Div {
    let field = |input: &gpui::Entity<gpui_component::input::InputState>| {
        gpui::div()
            .h(px(40.0))
            .rounded(px(theme::RADIUS_SM))
            .bg(theme::surface_elevated())
            .child(
                Input::new(input)
                    .appearance(false)
                    .bordered(false)
                    .focus_bordered(false),
            )
    };
    action_card()
        .min_w(px(390.0))
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child("Share a location"),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child("Enter a static map pin. Wasabi does not request or track your device location."),
        )
        .child(field(&this.location_latitude_input))
        .child(field(&this.location_longitude_input))
        .child(field(&this.location_name_input))
        .child(field(&this.location_address_input))
        .children(this.send_error.clone().map(|error| {
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::danger())
                .child(error)
        }))
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-share-location", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button(
                        "confirm-share-location",
                        if this.share_sending { "Sending…" } else { "Send" },
                        false,
                    )
                    .when(!this.share_sending, |button| {
                        button.on_click(cx.listener(|this, _, _, cx| {
                            this.submit_shared_location(cx)
                        }))
                    }),
                ),
        )
}

fn leave_group_confirmation(
    target: crate::views::root::GroupLeaveTarget,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let (title, detail) = leave_group_confirmation_copy(&target);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-leave-group", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button("confirm-leave-group", "Leave group", true)
                        .on_click(cx.listener(|this, _, _, cx| this.run_confirmed_leave_group(cx))),
                ),
        )
}

fn leave_group_confirmation_copy(
    target: &crate::views::root::GroupLeaveTarget,
) -> (String, &'static str) {
    (
        format!("Leave “{}”?", target.group_name),
        "You will stop receiving new messages after the linked account accepts the request. Existing history stays on this device until you delete the chat.",
    )
}

fn group_member_action_sheet(
    target: crate::views::root::GroupMemberTarget,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let role_action = match target.participant_role {
        wasabi_domain::ParticipantRole::Member => Some((
            "promote-group-member",
            "Make group admin…",
            crate::views::root::GroupMemberActionKind::Promote,
        )),
        wasabi_domain::ParticipantRole::Admin => Some((
            "demote-group-member",
            "Dismiss as admin…",
            crate::views::root::GroupMemberActionKind::Demote,
        )),
        wasabi_domain::ParticipantRole::SuperAdmin => None,
    };
    let role_target = target.clone();
    let remove_target = target.clone();
    action_card()
        .child(
            gpui::div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    gpui::div()
                        .flex()
                        .flex_col()
                        .gap(px(2.0))
                        .child(
                            gpui::div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme::text_primary())
                                .child("Manage participant"),
                        )
                        .child(
                            gpui::div()
                                .text_size(px(theme::TEXT_SIZE_SM))
                                .text_color(theme::text_secondary())
                                .child(target.participant_name.clone()),
                        ),
                )
                .child(
                    sheet_button("close-group-member-actions", "Close", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                ),
        )
        .children(role_action.map(|(id, label, kind)| {
            sheet_button(id, label, false).on_click(cx.listener(move |this, _, _, cx| {
                this.confirm_group_member_action(role_target.clone(), kind, cx)
            }))
        }))
        .child(
            sheet_button("remove-group-member", "Remove from group…", true).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.confirm_group_member_action(
                        remove_target.clone(),
                        crate::views::root::GroupMemberActionKind::Remove,
                        cx,
                    )
                },
            )),
        )
}

fn group_member_confirmation(
    action: crate::views::root::GroupMemberAction,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let (title, detail, confirm, confirm_id, danger) = group_member_confirmation_copy(&action);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-group-member-action", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(sheet_button(confirm_id, confirm, danger).on_click(
                    cx.listener(|this, _, _, cx| this.run_confirmed_group_member_action(cx)),
                )),
        )
}

fn invite_link_reset_confirmation(
    target: crate::views::root::InviteLinkResetTarget,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let (title, detail, confirm, confirm_id) = invite_link_reset_confirmation_copy(&target);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-reset-invite-link", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(sheet_button(confirm_id, confirm, true).on_click(
                    cx.listener(|this, _, _, cx| this.run_confirmed_reset_invite_link(cx)),
                )),
        )
}

fn invite_link_reset_confirmation_copy(
    target: &crate::views::root::InviteLinkResetTarget,
) -> (String, &'static str, &'static str, &'static str) {
    (
        format!("Reset the invite link for “{}”?", target.group_name),
        "Anyone with the old link can no longer join.",
        "Reset link",
        "confirm-reset-invite-link",
    )
}

pub(crate) fn invite_link_error_copy(error: &wasabi_domain::ServiceError) -> &'static str {
    match error.kind {
        wasabi_domain::ErrorKind::NotConnected => "Connect to load the invite link",
        wasabi_domain::ErrorKind::RateLimited => {
            "Too many invite-link requests. Try again shortly."
        }
        wasabi_domain::ErrorKind::Timeout => "The invite link request timed out. Try again.",
        wasabi_domain::ErrorKind::InvalidRequest => "This group cannot provide an invite link.",
        wasabi_domain::ErrorKind::Protocol => "WhatsApp refused this invite-link request.",
        _ => error.ui_message(),
    }
}

fn join_request_confirmation(
    action: crate::views::root::JoinRequestAction,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let (title, detail, confirm, confirm_id, danger) = join_request_confirmation_copy(&action);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-join-request-action", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button(confirm_id, confirm, danger).on_click(
                        cx.listener(|this, _, _, cx| this.run_confirmed_join_request(cx)),
                    ),
                ),
        )
}

fn join_request_confirmation_copy(
    action: &crate::views::root::JoinRequestAction,
) -> (String, &'static str, &'static str, &'static str, bool) {
    match action.kind {
        crate::views::root::JoinRequestActionKind::Approve => (
            format!(
                "Approve “{}” to join “{}”?",
                action.target.participant_name, action.target.group_name
            ),
            "They will be added only after the linked account accepts the request.",
            "Approve",
            "confirm-approve-join-request",
            false,
        ),
        crate::views::root::JoinRequestActionKind::Decline => (
            format!(
                "Decline “{}” from joining “{}”?",
                action.target.participant_name, action.target.group_name
            ),
            "They will not be added to the group.",
            "Decline",
            "confirm-decline-join-request",
            true,
        ),
    }
}

fn group_member_confirmation_copy(
    action: &crate::views::root::GroupMemberAction,
) -> (String, &'static str, &'static str, &'static str, bool) {
    match action.kind {
        crate::views::root::GroupMemberActionKind::Promote => (
            format!("Make “{}” a group admin?", action.target.participant_name),
            "Group admins can add and remove participants and change group settings.",
            "Make admin",
            "confirm-promote-group-member",
            false,
        ),
        crate::views::root::GroupMemberActionKind::Demote => (
            format!("Dismiss “{}” as admin?", action.target.participant_name),
            "They will remain in the group as a participant but lose admin controls.",
            "Dismiss admin",
            "confirm-demote-group-member",
            false,
        ),
        crate::views::root::GroupMemberActionKind::Remove => (
            format!(
                "Remove “{}” from “{}”?",
                action.target.participant_name, action.target.group_name
            ),
            "They will be removed only after the linked account accepts the request.",
            "Remove",
            "confirm-remove-group-member",
            true,
        ),
    }
}

fn group_text_edit_card(
    this: &mut MainWindow,
    field: crate::views::root::GroupTextField,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let (title, detail, input, count, limit) = match field {
        crate::views::root::GroupTextField::Subject => {
            let input = this.group_info_subject_input.clone();
            let count = input.read(cx).value().chars().count();
            (
                "Edit group name",
                "The new name is synchronized with every participant.",
                input,
                count,
                wasabi_domain::GROUP_SUBJECT_MAX_CHARS,
            )
        }
        crate::views::root::GroupTextField::Description => {
            let input = this.group_info_description_input.clone();
            let count = input.read(cx).value().chars().count();
            (
                "Edit group description",
                "Leave this empty to remove the current description.",
                input,
                count,
                wasabi_domain::GROUP_DESCRIPTION_MAX_CHARS,
            )
        }
    };
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(Input::new(&input).cleanable(true))
        .child(
            gpui::div()
                .flex()
                .justify_between()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(if count > limit {
                    theme::danger()
                } else {
                    theme::text_secondary()
                })
                .child(format!("{count} / {limit} characters"))
                .children(
                    this.group_text_edit_error
                        .clone()
                        .map(|error| gpui::div().text_color(theme::danger()).child(error)),
                ),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-group-text-edit", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button("save-group-text-edit", "Save", false)
                        .on_click(cx.listener(|this, _, _, cx| this.submit_group_text_edit(cx))),
                ),
        )
}

fn message_action_sheet(
    this: &mut MainWindow,
    message: wasabi_domain::MessageId,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let Some(row) = this
        .messages
        .rows
        .iter()
        .find(|row| row.id == message)
        .cloned()
    else {
        return action_card().child("This message is no longer available");
    };
    let preview = messages::body_text(&row);
    let can_copy = matches!(
        row.kind,
        wasabi_domain::MessageKind::Text { .. }
            | wasabi_domain::MessageKind::System { .. }
            | wasabi_domain::MessageKind::Location { .. }
            | wasabi_domain::MessageKind::Contact { .. }
            | wasabi_domain::MessageKind::Poll { .. }
            | wasabi_domain::MessageKind::Interactive { .. }
            | wasabi_domain::MessageKind::InteractiveReply { .. }
            | wasabi_domain::MessageKind::Event { .. }
            | wasabi_domain::MessageKind::GroupInvite { .. }
    );
    let starred = row.starred;
    let star_action = wasabi_domain::MessageAction::Star {
        target: (&row).into(),
        starred: !starred,
    };
    let delete_for_me = wasabi_domain::MessageAction::DeleteForMe {
        target: (&row).into(),
        delete_media: false,
    };
    let revoke = (row.direction == wasabi_domain::MessageDirection::Outgoing).then(|| {
        wasabi_domain::MessageAction::RevokeForEveryone {
            target: (&row).into(),
        }
    });
    let retry = (row.direction == wasabi_domain::MessageDirection::Outgoing
        && row.status == wasabi_domain::MessageStatus::Failed)
        .then(|| row.id.clone());
    let reply = (!row.revoked && !matches!(row.kind, wasabi_domain::MessageKind::System { .. }))
        .then(|| row.id.clone());
    let edit = row
        .can_edit_text_at(chrono::Utc::now().timestamp_millis())
        .then(|| row.id.clone());
    let forward = row
        .can_forward()
        .then(|| wasabi_domain::MessageActionTarget::from(&row));
    let ready_cached_media = media_descriptor(&row.kind).and_then(|media| {
        match this
            .media_downloads
            .get(&(row.chat.clone(), media.id.clone()))
        {
            Some(crate::views::root::MediaDownloadUi::Ready(path)) => Some((
                media.id.clone(),
                suggested_save_name(&row.kind, Some(path.as_path())),
            )),
            _ => None,
        }
    });
    let send_as_sticker = matches!(row.kind, wasabi_domain::MessageKind::Image { .. })
        && ready_cached_media.is_some();

    action_card()
        .child(
            gpui::div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    gpui::div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .text_color(theme::text_primary())
                        .child("Message actions"),
                )
                .child(
                    sheet_button("close-message-actions", "Close", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                ),
        )
        .child(
            gpui::div()
                .max_h(px(72.0))
                .overflow_hidden()
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::canvas())
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(preview),
        )
        .child(gpui::div().flex().items_center().gap(px(6.0)).children(
            ["👍", "❤️", "😂", "😮", "😢"].into_iter().map(|emoji| {
                let message = message.clone();
                sheet_button(emoji, emoji, false).on_click(cx.listener(move |this, _, _, cx| {
                    this.react_to_message(message.clone(), emoji.to_string(), cx)
                }))
            }),
        ))
        .when(can_copy, |card| {
            let message = message.clone();
            card.child(sheet_button("copy-message", "Copy text", false).on_click(
                cx.listener(move |this, _, _, cx| this.copy_message(message.clone(), cx)),
            ))
        })
        .when_some(reply, |card, message| {
            card.child(
                sheet_button("reply-to-message", "Reply", false).on_click(cx.listener(
                    move |this, _, window, cx| this.begin_reply(message.clone(), window, cx),
                )),
            )
        })
        .when_some(forward, |card, target| {
            card.child(
                sheet_button("forward-message", "Forward…", false).on_click(cx.listener(
                    move |this, _, window, cx| this.open_forward_picker(target.clone(), window, cx),
                )),
            )
        })
        .when_some(edit, |card, message| {
            card.child(sheet_button("edit-message", "Edit", false).on_click(
                cx.listener(move |this, _, window, cx| {
                    this.begin_edit(message.clone(), window, cx)
                }),
            ))
        })
        .when_some(ready_cached_media, |card, (media, suggested)| {
            let save_chat = row.chat.clone();
            let save_media = media.clone();
            let reveal_chat = row.chat.clone();
            card.child(
                sheet_button("save-as-media", "Save as…", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.save_downloaded_media(
                            save_chat.clone(),
                            save_media.clone(),
                            suggested.clone(),
                            cx,
                        )
                    },
                )),
            )
            .child(
                sheet_button("reveal-in-files", "Reveal in Files", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.reveal_downloaded_media(reveal_chat.clone(), media.clone(), cx)
                    },
                )),
            )
        })
        .when(send_as_sticker, |card| {
            let chat = row.chat.clone();
            let media = media_descriptor(&row.kind)
                .map(|media| media.id.clone())
                .expect("image media");
            card.child(
                sheet_button("send-as-sticker", "Send as sticker", false).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.send_image_as_sticker(chat.clone(), media.clone(), cx)
                    },
                )),
            )
        })
        .when_some(retry, |card, message| {
            card.child(
                sheet_button("retry-message-from-actions", "Retry send", false).on_click(
                    cx.listener(move |this, _, _, cx| this.retry_message(message.clone(), cx)),
                ),
            )
        })
        .child(
            sheet_button(
                "toggle-star-from-actions",
                if starred {
                    "Unstar message"
                } else {
                    "Star message"
                },
                false,
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.message_overlay = None;
                this.perform_message_action(star_action.clone(), cx)
            })),
        )
        .child(
            sheet_button("delete-message-local", "Delete for me…", true).on_click(cx.listener(
                move |this, _, _, cx| this.confirm_message_action(delete_for_me.clone(), cx),
            )),
        )
        .when_some(revoke, |card, revoke| {
            card.child(
                sheet_button("revoke-message", "Delete for everyone…", true).on_click(cx.listener(
                    move |this, _, _, cx| this.confirm_message_action(revoke.clone(), cx),
                )),
            )
        })
}

fn message_delete_confirmation(
    this: &MainWindow,
    action: wasabi_domain::MessageAction,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let target = action.target();
    let preview = this
        .messages
        .rows
        .iter()
        .find(|row| row.id == target.message)
        .map(messages::body_text)
        .unwrap_or_else(|| "Selected message".to_string());
    let (title, detail, confirm) = match action {
        wasabi_domain::MessageAction::DeleteForMe { .. } => (
            "Delete message for you?",
            "This removes the message from your view. Other participants will still see it.",
            "Delete for me",
        ),
        wasabi_domain::MessageAction::RevokeForEveryone { .. } => (
            "Delete message for everyone?",
            "WhatsApp will replace this sent message with a deletion notice when revocation is allowed.",
            "Delete for everyone",
        ),
        _ => (
            "Confirm message action?",
            "This action will be synchronized.",
            "Confirm",
        ),
    };
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .max_h(px(64.0))
                .overflow_hidden()
                .rounded(px(theme::RADIUS_SM))
                .bg(theme::canvas())
                .px(px(10.0))
                .py(px(8.0))
                .text_size(px(theme::TEXT_SIZE_SM))
                .child(preview),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-message-delete", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button("confirm-message-delete", confirm, true).on_click(
                        cx.listener(|this, _, _, cx| this.run_confirmed_message_action(cx)),
                    ),
                ),
        )
}

fn chat_action_confirmation(
    this: &MainWindow,
    action: wasabi_domain::ChatAction,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let name = this
        .chats
        .chats
        .iter()
        .find(|chat| chat.id == *action.chat())
        .map(chats::fallback_name)
        .unwrap_or_else(|| "this conversation".to_string());
    let (title, detail, confirm, confirm_id) = chat_confirmation_copy(&action, &name);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-chat-action", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button(confirm_id, confirm, true)
                        .on_click(cx.listener(|this, _, _, cx| this.run_confirmed_chat_action(cx))),
                ),
        )
}

fn contact_action_confirmation(
    this: &MainWindow,
    action: wasabi_domain::ContactAction,
    cx: &mut Context<MainWindow>,
) -> gpui::Div {
    let name = this
        .conversation_details
        .as_ref()
        .and_then(|details| match details {
            wasabi_domain::ConversationDetails::Direct(details) => {
                Some(details.display_name.clone())
            }
            wasabi_domain::ConversationDetails::Group(_) => None,
        })
        .or_else(|| {
            this.chats
                .chats
                .iter()
                .find(|chat| chat.id.as_str() == action.jid().as_str())
                .map(chats::fallback_name)
        })
        .unwrap_or_else(|| "this contact".to_string());
    let (title, detail, confirm, confirm_id) = contact_confirmation_copy(&action, &name);
    action_card()
        .child(
            gpui::div()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme::text_primary())
                .child(title),
        )
        .child(
            gpui::div()
                .text_size(px(theme::TEXT_SIZE_SM))
                .text_color(theme::text_secondary())
                .child(detail),
        )
        .child(
            gpui::div()
                .flex()
                .justify_end()
                .gap(px(8.0))
                .child(
                    sheet_button("cancel-contact-action", "Cancel", false)
                        .on_click(cx.listener(|this, _, _, cx| this.close_message_overlay(cx))),
                )
                .child(
                    sheet_button(confirm_id, confirm, true).on_click(
                        cx.listener(|this, _, _, cx| this.run_confirmed_contact_action(cx)),
                    ),
                ),
        )
}

fn contact_confirmation_copy(
    action: &wasabi_domain::ContactAction,
    name: &str,
) -> (String, &'static str, &'static str, &'static str) {
    match action {
        wasabi_domain::ContactAction::Block { .. } => (
            format!("Block “{name}”?"),
            "They will no longer be able to message you. The conversation stays in your chat list, and the saved name is not removed.",
            "Block",
            "confirm-block-contact",
        ),
        wasabi_domain::ContactAction::Unblock { .. } => (
            format!("Unblock “{name}”?"),
            "They will be able to message you again.",
            "Unblock",
            "confirm-unblock-contact",
        ),
        wasabi_domain::ContactAction::Remove { .. } => (
            format!("Delete contact “{name}”?"),
            "This removes the saved name from your address book. The conversation stays in your chat list, and this person is not blocked.",
            "Delete contact",
            "confirm-delete-contact",
        ),
    }
}

fn chat_confirmation_copy(
    action: &wasabi_domain::ChatAction,
    name: &str,
) -> (String, &'static str, &'static str, &'static str) {
    match action {
        wasabi_domain::ChatAction::Clear { .. } => (
            format!("Clear messages in “{name}”?"),
            "Messages are removed from this chat after synchronization. Starred messages remain in the chat, and downloaded files stay on this device.",
            "Clear messages",
            "confirm-clear-chat",
        ),
        wasabi_domain::ChatAction::Delete { .. } => (
            format!("Delete chat with “{name}”?"),
            "This removes the conversation from your chat list after synchronization. It does not delete messages from other participants, and downloaded files stay on this device.",
            "Delete chat",
            "confirm-delete-chat",
        ),
        _ => (
            format!("Update “{name}”?"),
            "This action will be synchronized with your linked account.",
            "Confirm",
            "confirm-chat-action",
        ),
    }
}

fn action_card() -> gpui::Div {
    gpui::div()
        .w(px(500.0))
        .max_w_full()
        .rounded(px(theme::RADIUS_MODAL))
        .border_1()
        .border_color(theme::border())
        .bg(theme::surface_elevated())
        .shadow(theme::modal_shadow())
        .px(px(24.0))
        .pt(px(22.0))
        .pb(px(20.0))
        .flex()
        .flex_col()
        .gap(px(10.0))
}

fn sheet_button(id: &'static str, label: &'static str, danger: bool) -> gpui::Stateful<gpui::Div> {
    gpui::div()
        .id(id)
        .cursor_pointer()
        .rounded(px(theme::RADIUS_MD))
        .border_1()
        .border_color(theme::border())
        .px(px(10.0))
        .py(px(7.0))
        .hover(|style| style.bg(theme::row_hover()))
        .active(|style| style.bg(theme::surface_emphasized()))
        .text_size(px(theme::TEXT_SIZE_SM))
        .text_color(if danger {
            theme::danger()
        } else {
            theme::text_primary()
        })
        .child(label)
}

/// Width is ignored by the vertical list; only heights matter.
#[cfg(test)]
mod tests {
    use super::{
        CachedMediaAccess, chat_confirmation_copy, classify_cached_media,
        contact_confirmation_copy, format_bytes, group_member_confirmation_copy,
        invite_link_error_copy, invite_link_reset_confirmation_copy,
        join_request_confirmation_copy, leave_group_confirmation_copy, maps_url,
        messages_share_visual_group, paints_downloaded_image_thumbnail, suggested_save_name,
    };
    use wasabi_domain::MessageKind;

    fn text_row(
        id: &str,
        sender: &str,
        direction: wasabi_domain::MessageDirection,
        timestamp_ms: i64,
    ) -> wasabi_domain::MessageRow {
        wasabi_domain::MessageRow {
            id: wasabi_domain::MessageId::new(id),
            chat: wasabi_domain::ChatId::new("preview-chat@s.whatsapp.net"),
            direction,
            sender: wasabi_domain::SenderJid {
                bare: sender.to_string(),
                push_name: None,
            },
            timestamp_ms,
            seq: wasabi_domain::LocalCursor(timestamp_ms),
            kind: wasabi_domain::MessageKind::Text {
                body: id.to_string(),
            },
            quoted: None,
            reactions: Vec::new(),
            status: wasabi_domain::MessageStatus::Delivered,
            edited_at_ms: None,
            revoked: false,
            starred: false,
        }
    }

    #[test]
    fn visual_groups_require_same_sender_direction_and_close_timestamps() {
        use wasabi_domain::MessageDirection;

        let first = text_row("one", "a@s.whatsapp.net", MessageDirection::Incoming, 1_000);
        let same = text_row(
            "two",
            "a@s.whatsapp.net",
            MessageDirection::Incoming,
            61_000,
        );
        assert!(messages_share_visual_group(&first, &same));

        let other_sender = text_row(
            "three",
            "b@s.whatsapp.net",
            MessageDirection::Incoming,
            62_000,
        );
        assert!(!messages_share_visual_group(&same, &other_sender));

        let outgoing = text_row(
            "four",
            "a@s.whatsapp.net",
            MessageDirection::Outgoing,
            62_000,
        );
        assert!(!messages_share_visual_group(&same, &outgoing));

        let stale = text_row(
            "five",
            "a@s.whatsapp.net",
            MessageDirection::Incoming,
            401_001,
        );
        assert!(!messages_share_visual_group(&first, &stale));
    }

    #[test]
    fn system_messages_break_visual_groups() {
        use wasabi_domain::MessageDirection;

        let text = text_row("one", "a@s.whatsapp.net", MessageDirection::Incoming, 1_000);
        let mut system = text_row(
            "system",
            "a@s.whatsapp.net",
            MessageDirection::Incoming,
            2_000,
        );
        system.kind = wasabi_domain::MessageKind::System {
            text: "Security code changed".to_string(),
        };
        let after = text_row("two", "a@s.whatsapp.net", MessageDirection::Incoming, 3_000);

        assert!(!messages_share_visual_group(&text, &system));
        assert!(!messages_share_visual_group(&system, &after));
    }

    fn test_media() -> wasabi_domain::MediaDescriptor {
        wasabi_domain::MediaDescriptor {
            id: wasabi_domain::MediaId::new("media-a"),
            mime_type: None,
            file_name: None,
            file_size: None,
            duration_seconds: None,
            width: None,
            height: None,
            availability: wasabi_domain::MediaAvailability::Remote,
        }
    }

    #[test]
    fn suggested_save_name_prefers_document_filename() {
        let mut media = test_media();
        media.file_name = Some("Quarterly report.pdf".to_string());
        media.mime_type = Some("application/pdf".to_string());
        let hash_path = std::path::Path::new(
            "/cache/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        );
        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Document { media },
                Some(hash_path)
            ),
            "Quarterly report.pdf"
        );
    }

    #[test]
    fn suggested_save_name_uses_image_mime_and_kind_fallback() {
        let hash_path = std::path::Path::new(
            "/cache/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        );
        let mut png = test_media();
        png.mime_type = Some("image/png".to_string());
        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Image {
                    caption: None,
                    media: png,
                },
                Some(hash_path),
            ),
            "photo.png"
        );

        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Image {
                    caption: None,
                    media: test_media(),
                },
                Some(hash_path),
            ),
            "photo.jpg"
        );
        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Video {
                    caption: None,
                    video_note: false,
                    media: test_media(),
                },
                Some(hash_path),
            ),
            "video.mp4"
        );
        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Audio {
                    voice_note: true,
                    media: test_media(),
                },
                Some(hash_path),
            ),
            "audio.ogg"
        );
        assert_eq!(
            suggested_save_name(
                &wasabi_domain::MessageKind::Sticker {
                    animated: false,
                    media: test_media(),
                },
                Some(hash_path),
            ),
            "sticker.webp"
        );
    }

    #[test]
    fn suggested_save_name_does_not_leak_cache_hash_when_kind_exists() {
        let hash = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
        let hash_path = std::path::Path::new("/cache").join(hash);
        let name = suggested_save_name(
            &wasabi_domain::MessageKind::Image {
                caption: None,
                media: test_media(),
            },
            Some(&hash_path),
        );
        assert_eq!(name, "photo.jpg");
        assert!(!name.contains(hash));
        assert!(!name.contains("cccc"));
    }

    #[test]
    fn missing_cache_file_is_classified_as_unavailable() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("evicted-payload");
        assert_eq!(classify_cached_media(&missing), CachedMediaAccess::Missing);

        let present = dir.path().join("payload");
        std::fs::write(&present, b"ok").expect("write cache file");
        assert_eq!(
            classify_cached_media(&present),
            CachedMediaAccess::Available
        );
        assert_eq!(
            classify_cached_media(dir.path()),
            CachedMediaAccess::Missing
        );
    }

    #[test]
    fn image_and_sticker_kinds_paint_downloaded_thumbnails() {
        use wasabi_domain::MessageKind;
        let media = test_media();
        assert!(paints_downloaded_image_thumbnail(&MessageKind::Image {
            caption: None,
            media: media.clone(),
        }));
        assert!(paints_downloaded_image_thumbnail(&MessageKind::Sticker {
            animated: false,
            media: media.clone(),
        }));
        assert!(paints_downloaded_image_thumbnail(&MessageKind::Sticker {
            animated: true,
            media: media.clone(),
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Video {
            caption: None,
            video_note: false,
            media: media.clone(),
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Audio {
            voice_note: false,
            media: media.clone(),
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Document {
            media: media.clone(),
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Location {
            name: None,
            address: None,
            latitude: Some("1.0".to_string()),
            longitude: Some("2.0".to_string()),
            live: false,
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Contact {
            display_name: "Jordan Blake".to_string(),
            contacts: 1,
        }));
    }

    #[test]
    fn reduce_motion_keeps_animated_stickers_still() {
        assert!(wasabi_media::play_animated_sticker(true, true, false));
        assert!(!wasabi_media::play_animated_sticker(true, true, true));
        assert!(!wasabi_media::play_animated_sticker(true, false, false));
        assert!(!wasabi_media::play_animated_sticker(false, true, false));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Location {
            name: None,
            address: None,
            latitude: Some("1.0".to_string()),
            longitude: Some("2.0".to_string()),
            live: false,
        }));
        assert!(!paints_downloaded_image_thumbnail(&MessageKind::Contact {
            display_name: "Jordan Blake".to_string(),
            contacts: 1,
        }));
    }

    #[test]
    fn maps_url_requires_both_coordinates() {
        assert_eq!(
            maps_url(Some("37.808"), Some("-122.4095")).as_deref(),
            Some("https://maps.google.com/?q=37.808,-122.4095")
        );
        assert_eq!(maps_url(Some("37.808"), None), None);
        assert_eq!(maps_url(Some(" "), Some("-122.4095")), None);
    }

    #[test]
    fn formats_media_sizes_for_desktop_cards() {
        assert_eq!(format_bytes(900), "900 B");
        assert_eq!(format_bytes(184_000), "180 KB");
        assert_eq!(format_bytes(2_830_000), "2.7 MB");
    }

    #[test]
    fn destructive_chat_confirmations_name_and_distinguish_the_target() {
        let clear = wasabi_domain::ChatAction::Clear {
            chat: wasabi_domain::ChatId::new("a@s.whatsapp.net"),
            delete_starred: false,
            delete_media: false,
        };
        let delete = wasabi_domain::ChatAction::Delete {
            chat: wasabi_domain::ChatId::new("a@s.whatsapp.net"),
            delete_media: false,
        };

        let clear_copy = chat_confirmation_copy(&clear, "Avery Chen");
        let delete_copy = chat_confirmation_copy(&delete, "Avery Chen");
        assert!(clear_copy.0.contains("Avery Chen"));
        assert!(clear_copy.1.contains("Starred messages"));
        assert_eq!(clear_copy.2, "Clear messages");
        assert!(delete_copy.0.contains("Avery Chen"));
        assert!(delete_copy.1.contains("other participants"));
        assert_eq!(delete_copy.2, "Delete chat");
    }

    #[test]
    fn contact_confirmations_name_the_person_and_delete_keeps_the_chat() {
        let jid = wasabi_domain::ChatId::new("a@s.whatsapp.net");
        let block = wasabi_domain::ContactAction::Block { jid: jid.clone() };
        let remove = wasabi_domain::ContactAction::Remove { jid };

        let block_copy = contact_confirmation_copy(&block, "Avery Chen");
        let remove_copy = contact_confirmation_copy(&remove, "Avery Chen");

        assert!(block_copy.0.contains("Avery Chen"));
        assert_eq!(block_copy.2, "Block");
        assert_eq!(block_copy.3, "confirm-block-contact");
        assert!(remove_copy.0.contains("Avery Chen"));
        assert!(remove_copy.1.contains("saved name"));
        assert!(!remove_copy.1.to_lowercase().contains("deletes the chat"));
        assert!(!remove_copy.1.to_lowercase().contains("delete the chat"));
        assert!(!remove_copy.1.contains("Delete chat"));
        assert_eq!(remove_copy.2, "Delete contact");
        assert_eq!(remove_copy.3, "confirm-delete-contact");
        assert_ne!(remove_copy.3, "confirm-delete-chat");
    }

    #[test]
    fn group_member_confirmations_name_the_exact_person_and_group() {
        let target = crate::views::root::GroupMemberTarget {
            chat: wasabi_domain::ChatId::new("preview-group@g.us"),
            group_name: "Weekend hiking crew".to_string(),
            participant: wasabi_domain::ChatId::new("preview-avery@s.whatsapp.net"),
            participant_name: "Avery Chen".to_string(),
            participant_role: wasabi_domain::ParticipantRole::Admin,
        };
        let removal = crate::views::root::GroupMemberAction {
            target,
            kind: crate::views::root::GroupMemberActionKind::Remove,
        };

        let copy = group_member_confirmation_copy(&removal);

        assert!(copy.0.contains("Avery Chen"));
        assert!(copy.0.contains("Weekend hiking crew"));
        assert_eq!(copy.2, "Remove");
        assert!(copy.4);
    }

    #[test]
    fn leave_group_confirmation_names_history_behavior() {
        let target = crate::views::root::GroupLeaveTarget {
            chat: wasabi_domain::ChatId::new("preview-group@g.us"),
            group_name: "Weekend hiking crew".to_string(),
        };

        let copy = leave_group_confirmation_copy(&target);

        assert!(copy.0.contains("Weekend hiking crew"));
        assert!(copy.1.contains("Existing history"));
        assert!(copy.1.contains("linked account accepts"));
    }

    #[test]
    fn join_request_confirmations_name_the_exact_person_and_group() {
        let target = crate::views::root::JoinRequestTarget {
            chat: wasabi_domain::ChatId::new("preview-group@g.us"),
            group_name: "Weekend hiking crew".to_string(),
            participant: wasabi_domain::ChatId::new("preview-avery@s.whatsapp.net"),
            participant_name: "Avery Chen".to_string(),
        };
        let approve = crate::views::root::JoinRequestAction {
            target: target.clone(),
            kind: crate::views::root::JoinRequestActionKind::Approve,
        };
        let decline = crate::views::root::JoinRequestAction {
            target,
            kind: crate::views::root::JoinRequestActionKind::Decline,
        };

        let approve_copy = join_request_confirmation_copy(&approve);
        let decline_copy = join_request_confirmation_copy(&decline);

        assert!(approve_copy.0.contains("Avery Chen"));
        assert!(approve_copy.0.contains("Weekend hiking crew"));
        assert_eq!(approve_copy.2, "Approve");
        assert!(!approve_copy.4);
        assert!(decline_copy.0.contains("Avery Chen"));
        assert!(decline_copy.0.contains("Weekend hiking crew"));
        assert_eq!(decline_copy.2, "Decline");
        assert!(decline_copy.4);
    }

    #[test]
    fn invite_link_reset_confirmation_names_the_exact_group() {
        let target = crate::views::root::InviteLinkResetTarget {
            chat: wasabi_domain::ChatId::new("preview-group@g.us"),
            group_name: "Weekend hiking crew".to_string(),
        };

        let copy = invite_link_reset_confirmation_copy(&target);

        assert!(copy.0.contains("Weekend hiking crew"));
        assert_eq!(copy.1, "Anyone with the old link can no longer join.");
        assert_eq!(copy.2, "Reset link");
        assert_eq!(copy.3, "confirm-reset-invite-link");
    }

    #[test]
    fn invite_link_errors_are_actionable_and_omit_detail() {
        use wasabi_domain::{ErrorKind, ServiceError};

        let cases = [
            (ErrorKind::NotConnected, "Connect to load the invite link"),
            (
                ErrorKind::RateLimited,
                "Too many invite-link requests. Try again shortly.",
            ),
            (
                ErrorKind::Timeout,
                "The invite link request timed out. Try again.",
            ),
            (
                ErrorKind::InvalidRequest,
                "This group cannot provide an invite link.",
            ),
            (
                ErrorKind::Protocol,
                "WhatsApp refused this invite-link request.",
            ),
            (ErrorKind::Internal, "Internal error"),
        ];
        for (kind, expected) in cases {
            let error = ServiceError::new(kind, "group operation failed");
            let copy = invite_link_error_copy(&error);
            assert_eq!(copy, expected);
            assert!(!copy.contains("group operation failed"));
            assert!(!copy.contains("https://"));
            assert!(!copy.contains("@g.us"));
        }
    }
}
