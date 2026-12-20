//! The Updates page: Status from contacts, and the Channels followed.
//! Channels open in the ordinary thread view, read-only.

use std::time::{Duration, Instant};

use gpui::{Context, SharedString, div, prelude::*, px, rgb, rgba};

use super::media::Photo;
use super::{Wasabi, centered, read, short_time, theme};
use crate::model::{Kind, Message, Status, StatusPoster};
use crate::store::STATUS;
use crate::wa::Command;

/// Status posts disappear after a day.
const LIFETIME: i64 = 24 * 60 * 60;
/// How often opening the page refreshes the Channels followed.
const REFRESH: Duration = Duration::from_secs(10 * 60);

pub(super) fn since() -> i64 {
    chrono::Utc::now().timestamp() - LIFETIME
}

pub(super) fn is_channel(chat: &str) -> bool {
    chat.ends_with("@newsletter")
}

#[derive(Default)]
pub(super) struct Updates {
    pub posters: Vec<StatusPoster>,
    refreshed: Option<Instant>,
    /// First click on Unfollow arms it for this channel; the second unfollows.
    pub unfollow_armed: Option<String>,
}

/// Someone's Status posts, shown one at a time over the window.
pub(super) struct StatusView {
    /// Everyone's, as listed when opened, to move on to the next person.
    posters: Vec<StatusPoster>,
    at: usize,
    posts: Vec<Message>,
    index: usize,
    photo: Option<Photo>,
    /// First click on Delete arms it; the second deletes.
    delete_armed: bool,
}

impl Wasabi {
    /// Called on arriving at the page.
    pub(super) fn refresh_updates(&mut self) {
        if self.updates.refreshed.is_none_or(|t| t.elapsed() > REFRESH) {
            self.updates.refreshed = Some(Instant::now());
            let _ = self.commands.send(Command::Channels);
        }
    }

    pub(super) fn open_status(&mut self, at: usize, cx: &mut Context<Self>) {
        let posters = self.updates.posters.clone();
        let Some(poster) = posters.get(at) else {
            self.status = None;
            cx.notify();
            return;
        };
        let sender = poster.jid.clone();
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let posts = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        let since = since();
                        Ok(s.messages(STATUS, None, 500)?
                            .into_iter()
                            .filter(|m| {
                                m.sender_jid == sender
                                    && m.ts > since
                                    && !matches!(m.kind, Kind::Deleted | Kind::Unsupported)
                            })
                            .collect::<Vec<_>>())
                    })
                })
                .await
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                if posts.is_empty() {
                    this.status = None;
                } else {
                    // Start at the first one not seen yet.
                    let index = posts
                        .iter()
                        .position(|m| !m.from_me && m.status < Status::Read)
                        .unwrap_or(0);
                    this.status = Some(StatusView {
                        posters,
                        at,
                        posts,
                        index,
                        photo: None,
                        delete_armed: false,
                    });
                    this.show_post(cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Step through posts, then on to the next or previous person.
    pub(super) fn step_status(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(view) = self.status.as_mut() else {
            return;
        };
        match (forward, view.index) {
            (true, i) if i + 1 < view.posts.len() => view.index += 1,
            (false, i) if i > 0 => view.index -= 1,
            (true, _) => {
                let next = view.at + 1;
                return self.open_status(next, cx);
            }
            (false, _) if view.at > 0 => {
                let previous = view.at - 1;
                return self.open_status(previous, cx);
            }
            (false, _) => {}
        }
        self.show_post(cx);
        cx.notify();
    }

    fn show_post(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.status.as_mut() else {
            return;
        };
        view.delete_armed = false;
        let post = &view.posts[view.index];
        view.photo = (post.kind == Kind::Image && post.has_original)
            .then(|| Photo::load(post.media_key(), &self.commands, cx));
        if let Some(photo) = &view.photo {
            photo.observe(cx);
        }
        if !post.from_me && post.status < Status::Read {
            let _ = self.commands.send(Command::StatusSeen {
                sender: post.sender_jid.clone(),
                ts: post.ts,
            });
        }
    }

    /// The top of the Updates page: everyone with Status posts.
    pub(super) fn status_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let posters = &self.updates.posters;
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap_2()
            .pb_3()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .pr_4()
                    .child(heading("Status"))
                    .child(
                        div()
                            .id("new-status")
                            .px_2()
                            .rounded_md()
                            .cursor_pointer()
                            .text_xs()
                            .text_color(rgb(theme::accent()))
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.ask(super::prompt::Ask::Status, "", cx)
                            }))
                            .child("+ New status"),
                    ),
            )
            .child(if posters.is_empty() {
                div()
                    .px_5()
                    .h(px(40.))
                    .text_sm()
                    .text_color(rgb(theme::muted()))
                    .child("No updates in the last day")
                    .into_any_element()
            } else {
                div()
                    .id("status-strip")
                    .px_3()
                    .flex()
                    .gap_1()
                    .overflow_x_scroll()
                    .children(posters.iter().enumerate().map(|(i, p)| {
                        let ring = if p.unseen > 0 {
                            theme::accent()
                        } else {
                            theme::border()
                        };
                        div()
                            .id(SharedString::from(format!("status-{i}")))
                            .w(px(76.))
                            .flex_none()
                            .p_1()
                            .rounded(px(11.))
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap_1()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .on_click(cx.listener(move |this, _, _, cx| this.open_status(i, cx)))
                            .child(
                                div()
                                    .p(px(2.))
                                    .rounded_full()
                                    .border_2()
                                    .border_color(rgb(ring))
                                    .child(if p.jid == crate::store::ME {
                                        self.own_photo(50., cx)
                                    } else {
                                        self.portrait(&p.jid, &p.name, 50., cx)
                                    }),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .text_center()
                                    .text_xs()
                                    .truncate()
                                    .child(p.name.clone()),
                            )
                    }))
                    .into_any_element()
            })
    }

    pub(super) fn render_status(
        &self,
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement> {
        let view = self.status.as_ref()?;
        let poster = view.posters.get(view.at)?;
        let post = view.posts.get(view.index)?;
        let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
        // A phone-shaped frame, as Status is made on phones.
        let h = (vh - 140.).max(200.);
        let w = (h * 9. / 16.).min(vw - 64.);
        let content = match (post.kind, &view.photo) {
            (Kind::Image, Some(photo)) => photo.render((w, h), cx),
            (Kind::Text, _) => {
                let argb = post.details.background.unwrap_or(0xff_1f_6f_5c);
                div()
                    .size_full()
                    .rounded_lg()
                    .bg(rgba((argb << 8) | 0xff))
                    .p_8()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_center()
                    .text_size(px(22.))
                    .text_color(rgb(0xffffff))
                    .child(post.body.clone().unwrap_or_default())
                    .into_any_element()
            }
            _ => centered(div().text_color(rgb(0xffffff)).child(format!(
                "{}: open on your phone to view",
                crate::store::preview(post.kind, None)
            )))
            .into_any_element(),
        };
        let caption = (post.kind != Kind::Text)
            .then(|| post.body.clone())
            .flatten()
            .filter(|c| !c.is_empty());
        let side = |id: &'static str, forward: bool| {
            div()
                .id(id)
                .absolute()
                .top_0()
                .bottom_0()
                .w(px(w / 2.))
                .when(forward, |d| d.right_0())
                .when(!forward, |d| d.left_0())
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.step_status(forward, cx);
                }))
        };
        Some(
            div()
                .id("status-viewer")
                .absolute()
                .inset_0()
                .occlude()
                .bg(rgba(0x08090bf4))
                .text_color(rgb(0xffffff))
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_3()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.status = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .w(px(w))
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .flex()
                                .gap_1()
                                .children((0..view.posts.len()).map(|i| {
                                    div().flex_1().h(px(3.)).rounded_full().bg(rgba(
                                        if i <= view.index {
                                            0xffffffee
                                        } else {
                                            0xffffff44
                                        },
                                    ))
                                })),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    div()
                                        .font_weight(gpui::FontWeight::SEMIBOLD)
                                        .child(poster.name.clone()),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(rgba(0xffffffaa))
                                        .child(short_time(post.ts)),
                                )
                                .child(div().flex_1())
                                .when(post.from_me, |d| {
                                    let armed = view.delete_armed;
                                    let id = post.msg_id.clone();
                                    d.child(
                                        div()
                                            .id("delete-status")
                                            .cursor_pointer()
                                            .px_2()
                                            .rounded_md()
                                            .text_color(rgb(if armed {
                                                theme::danger()
                                            } else {
                                                0xffffff
                                            }))
                                            .hover(|s| s.bg(rgba(0xffffff23)))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                let Some(view) = this.status.as_mut() else {
                                                    return;
                                                };
                                                if view.delete_armed {
                                                    let _ =
                                                        this.commands.send(Command::DeleteStatus {
                                                            id: id.clone(),
                                                        });
                                                    this.status = None;
                                                } else {
                                                    view.delete_armed = true;
                                                }
                                                cx.notify();
                                            }))
                                            .child(if armed {
                                                "Delete for everyone?"
                                            } else {
                                                "Delete"
                                            }),
                                    )
                                })
                                .child(
                                    div()
                                        .id("close-status")
                                        .cursor_pointer()
                                        .px_2()
                                        .rounded_md()
                                        .hover(|s| s.bg(rgba(0xffffff23)))
                                        .child("Close ✕"),
                                ),
                        ),
                )
                .child(
                    div()
                        .relative()
                        .w(px(w))
                        .h(px(h))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(content)
                        .child(side("status-back", false))
                        .child(side("status-next", true)),
                )
                .children(caption.map(|c| div().max_w(px(w)).text_center().text_sm().child(c))),
        )
    }
}

impl Wasabi {
    /// The Channels heading, with a way to follow one by its link.
    pub(super) fn channels_heading(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .justify_between()
            .pr_4()
            .child(heading("Channels"))
            .child(
                div()
                    .id("follow-channel")
                    .px_2()
                    .rounded_md()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(rgb(theme::accent()))
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.ask(super::prompt::Ask::FollowChannel, "", cx)
                    }))
                    .child("+ Follow"),
            )
    }

    /// In an open channel's header: two clicks, so a slip doesn't unfollow.
    pub(super) fn unfollow_button(&self, chat: &str, cx: &mut Context<Self>) -> impl IntoElement {
        let armed = self.updates.unfollow_armed.as_deref() == Some(chat);
        let chat = chat.to_owned();
        div()
            .id("unfollow")
            .px_3()
            .py_1()
            .rounded_lg()
            .cursor_pointer()
            .text_xs()
            .text_color(rgb(if armed {
                theme::danger()
            } else {
                theme::muted()
            }))
            .hover(|s| s.bg(rgb(theme::raised())))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.updates.unfollow_armed.as_deref() == Some(chat.as_str()) {
                    this.updates.unfollow_armed = None;
                    let _ = this
                        .commands
                        .send(Command::UnfollowChannel { chat: chat.clone() });
                    this.close_chat(cx);
                } else {
                    this.updates.unfollow_armed = Some(chat.clone());
                }
                cx.notify();
            }))
            .child(if armed { "Unfollow?" } else { "Unfollow" })
    }
}

pub(super) fn heading(text: &'static str) -> impl IntoElement {
    div()
        .px_5()
        .pt_1()
        .text_xs()
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(rgb(theme::muted()))
        .child(text)
}

/// Shown where the composer would be: Channels are read-only here.
pub(super) fn read_only() -> impl IntoElement {
    div()
        .h(px(40.))
        .flex()
        .items_center()
        .justify_center()
        .text_sm()
        .text_color(rgb(theme::muted()))
        .child("Channel posts are read-only in wasabi")
}
