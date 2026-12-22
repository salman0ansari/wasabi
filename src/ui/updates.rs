//! The Updates page: Status from contacts, and the Channels followed.
//! Channels open in the ordinary thread view, read-only.

use std::time::{Duration, Instant};

use rune::{Align, Cursor, El, Tx, col, el, row, text};

use super::media::Photo;
use super::rt::{BODY, SMALL, When, color, style};
use super::video::{self, Video};
use super::{Wasabi, centered, muted, read, short_time, theme};
use crate::model::{Kind, MediaKey, Message, Status, StatusPoster};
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
    pub(super) video: Option<Box<Video>>,
    /// First click on Delete arms it; the second deletes.
    delete_armed: bool,
}

impl StatusView {
    /// Whether the post showing is the one with this file.
    pub(super) fn shows(&self, key: &MediaKey) -> bool {
        self.posts
            .get(self.index)
            .is_some_and(|p| p.media_key() == *key)
    }
}

/// A pressable word in the status viewer's top bar.
fn viewer_button(key: &'static str, label: &'static str, rgb: u32) -> El {
    el().key(key)
        .h(32.)
        .px(12.)
        .center()
        .radius(999.)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(0xffffff).alpha(0x23 as f32 / 255.))
        .child(text(label).font(BODY).color(color(rgb)))
}

/// A small accent link beside a heading.
fn heading_link(key: &'static str, label: &'static str) -> El {
    el().key(key)
        .h(32.)
        .px(12.)
        .center()
        .radius(999.)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::raised()))
        .child(
            text(label)
                .font(style(14., 600.))
                .color(color(theme::accent())),
        )
}

impl Wasabi {
    /// Called on arriving at the page.
    pub(super) fn refresh_updates(&mut self) {
        if self.updates.refreshed.is_none_or(|t| t.elapsed() > REFRESH) {
            self.updates.refreshed = Some(Instant::now());
            let _ = self.commands.send(Command::Channels);
        }
    }

    pub(super) fn open_status(&mut self, at: usize, _tx: &mut Tx) {
        let posters = self.updates.posters.clone();
        let Some(poster) = posters.get(at) else {
            self.status = None;
            return;
        };
        let sender = poster.jid.clone();
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.status_posts(&sender, since())).unwrap_or_default(),
            move |this, posts: Vec<Message>, tx| {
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
                        video: None,
                        delete_armed: false,
                    });
                    this.show_post(tx);
                }
            },
        )
        .detach();
    }

    /// Step through posts, then on to the next or previous person.
    pub(super) fn step_status(&mut self, forward: bool, tx: &mut Tx) {
        let Some(view) = self.status.as_mut() else {
            return;
        };
        match (forward, view.index) {
            (true, i) if i + 1 < view.posts.len() => view.index += 1,
            (false, i) if i > 0 => view.index -= 1,
            (true, _) => {
                let next = view.at + 1;
                return self.open_status(next, tx);
            }
            (false, _) if view.at > 0 => {
                let previous = view.at - 1;
                return self.open_status(previous, tx);
            }
            (false, _) => {}
        }
        self.show_post(tx);
    }

    fn show_post(&mut self, _tx: &mut Tx) {
        let Some(view) = self.status.as_mut() else {
            return;
        };
        view.delete_armed = false;
        let post = &view.posts[view.index];
        view.photo = (post.kind == Kind::Image && post.has_original)
            .then(|| Photo::load(post.media_key(), &self.app, &self.commands));
        let previous = view.video.take();
        let clip = (post.kind == Kind::Video && post.has_original).then(|| post.clone());
        if !post.from_me && post.status < Status::Read {
            let _ = self.commands.send(Command::StatusSeen {
                sender: post.sender_jid.clone(),
                ts: post.ts,
            });
        }
        if let Some(post) = clip {
            let video = self.status_video(&post, previous);
            if let Some(view) = self.status.as_mut() {
                view.video = Some(video);
            }
        }
    }

    /// The top of the Updates page: everyone with Status posts.
    pub(super) fn status_strip(&self) -> El {
        let posters = &self.updates.posters;
        col()
            .pb(8.)
            .child(
                row()
                    .center_y()
                    .justify_between()
                    .pr(8.)
                    .child(heading("Status"))
                    .child(heading_link("new-status", "+ New status").on_press(
                        |s: &mut Wasabi, tx: &mut Tx| s.ask(super::prompt::Ask::Status, "", tx),
                    )),
            )
            .child(if posters.is_empty() {
                col()
                    .px(20.)
                    .h(40.)
                    .child(muted("No updates in the last day"))
            } else {
                row()
                    .key("status-strip")
                    .px(10.)
                    .gap(4.)
                    .scroll_x()
                    .children(posters.iter().enumerate().map(|(i, p)| {
                        let ring = if p.unseen > 0 {
                            theme::accent()
                        } else {
                            theme::border()
                        };
                        col()
                            .key(format!("status-{i}"))
                            .w(80.)
                            .py(8.)
                            .px(4.)
                            .radius(12.)
                            .items_center()
                            .gap(4.)
                            .role("button")
                            .label(p.name.clone())
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.open_status(i, tx))
                            .child(
                                // 2 px of border and 2 px of space around the photo.
                                el().padding(4.).radius(999.).border(2., color(ring)).child(
                                    if p.jid == crate::store::ME {
                                        self.own_photo(50.)
                                    } else {
                                        self.portrait(&p.jid, &p.name, 50.)
                                    },
                                ),
                            )
                            .child(
                                text(p.name.clone())
                                    .font(SMALL)
                                    .color(color(theme::text()))
                                    .align(Align::Center)
                                    .truncate()
                                    .w_full(),
                            )
                    }))
            })
    }

    pub(super) fn render_status(&self) -> Option<El> {
        let view = self.status.as_ref()?;
        let poster = view.posters.get(view.at)?;
        let post = view.posts.get(view.index)?;
        let (vw, vh) = self.window.get();
        // A phone-shaped frame, as Status is made on phones.
        let h = (vh - 140.).max(200.);
        let w = (h * 9. / 16.).min(vw - 64.);
        let white = color(0xffffff);
        let clip = view
            .video
            .as_deref()
            .map(|v| video::on_status(self, post, v, (w, h)));
        let through = clip.as_ref().map_or(1., |(_, done)| *done);
        let content = match (post.kind, &view.photo) {
            (Kind::Video, _) if clip.is_some() => el().children(clip.map(|(shown, _)| shown)),
            (Kind::Image, Some(photo)) => photo.render((w, h)),
            (Kind::Text, _) => {
                let argb = post.details.background.unwrap_or(0xff_1f_6f_5c);
                col()
                    .size(w, h)
                    .radius(8.)
                    .fill(color(argb & 0xff_ff_ff))
                    .padding(32.)
                    .justify_center()
                    .child(
                        text(post.body.clone().unwrap_or_default())
                            .font(style(22., 400.))
                            .color(white)
                            .align(Align::Center)
                            .wrap(),
                    )
            }
            _ => centered(
                text(format!(
                    "{}: open on your phone to view",
                    crate::store::preview(post.kind, None)
                ))
                .font(BODY)
                .color(white)
                .align(Align::Center)
                .wrap(),
            ),
        };
        let caption = (post.kind != Kind::Text)
            .then(|| post.body.clone())
            .flatten()
            .filter(|c| !c.is_empty());
        let side = |key: &'static str, label: &'static str, forward: bool| {
            el().key(key)
                .absolute(if forward { w / 2. } else { 0. }, 0.)
                .size(w / 2., h)
                .role("button")
                .label(label)
                .cursor(Cursor::Pointer)
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.step_status(forward, tx))
        };
        let bars = row().gap(4.).children((0..view.posts.len()).map(|i| {
            let filled = match i.cmp(&view.index) {
                std::cmp::Ordering::Less => 1.,
                // A video's fills as it plays.
                std::cmp::Ordering::Equal => through,
                std::cmp::Ordering::Greater => 0.,
            };
            el().grow(1.)
                .h(3.)
                .radius(999.)
                .fill(white.alpha(0x44 as f32 / 255.))
                .child(
                    el().w_frac(filled)
                        .h(3.)
                        .radius(999.)
                        .fill(white.alpha(0xee as f32 / 255.)),
                )
        }));
        let top = row()
            .center_y()
            .gap(8.)
            .child(
                text(poster.name.clone())
                    .font(style(14., 600.))
                    .color(white),
            )
            .child(
                text(short_time(post.ts))
                    .font(SMALL)
                    .color(white.alpha(0xaa as f32 / 255.)),
            )
            .child(el().grow(1.))
            .when(post.from_me, |d| {
                let armed = view.delete_armed;
                let id = post.msg_id.clone();
                d.child(
                    viewer_button(
                        "delete-status",
                        if armed {
                            "Delete for everyone?"
                        } else {
                            "Delete"
                        },
                        if armed { theme::danger() } else { 0xffffff },
                    )
                    .on_press(move |s: &mut Wasabi| {
                        let Some(view) = s.status.as_mut() else {
                            return;
                        };
                        if view.delete_armed {
                            let _ = s.commands.send(Command::DeleteStatus { id: id.clone() });
                            s.status = None;
                        } else {
                            view.delete_armed = true;
                        }
                    }),
                )
            })
            .children(view.video.as_deref().map(video::mute_button))
            .child(
                viewer_button("close-status", "Close", 0xffffff)
                    .on_press(|s: &mut Wasabi| s.status = None),
            );
        Some(
            col()
                .key("status-viewer")
                .size(vw, vh)
                .fill(color(0x08090b).alpha(0xf4 as f32 / 255.))
                .items_center()
                .justify_center()
                .gap(12.)
                .on_background_press(|s: &mut Wasabi| s.status = None)
                .child(col().w(w).gap(8.).child(bars).child(top))
                .child(
                    el().size(w, h)
                        .center()
                        .child(content)
                        .child(side("status-back", "Previous status", false))
                        .child(side("status-next", "Next status", true)),
                )
                .when_some(caption, |d, c| {
                    d.child(
                        text(c)
                            .font(BODY)
                            .color(white)
                            .align(Align::Center)
                            .max_w(w)
                            .wrap(),
                    )
                }),
        )
    }

    /// The Channels heading, with a way to follow one by its link.
    pub(super) fn channels_heading(&self) -> El {
        row()
            .center_y()
            .justify_between()
            .pr(8.)
            .child(heading("Channels"))
            .child(heading_link("follow-channel", "+ Follow").on_press(
                |s: &mut Wasabi, tx: &mut Tx| s.ask(super::prompt::Ask::FollowChannel, "", tx),
            ))
    }

    /// In an open channel's header: two clicks, so a slip doesn't unfollow.
    pub(super) fn unfollow_button(&self, chat: &str) -> El {
        let armed = self.updates.unfollow_armed.as_deref() == Some(chat);
        let chat = chat.to_owned();
        let label = if armed { "Unfollow?" } else { "Unfollow" };
        el().key("unfollow")
            .h(32.)
            .px(12.)
            .center()
            .radius(999.)
            .role("button")
            .label(label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover_fill(color(theme::raised()))
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                if s.updates.unfollow_armed.as_deref() == Some(chat.as_str()) {
                    s.updates.unfollow_armed = None;
                    let _ = s
                        .commands
                        .send(Command::UnfollowChannel { chat: chat.clone() });
                    s.close_chat(tx);
                } else {
                    s.updates.unfollow_armed = Some(chat.clone());
                }
            })
            .child(text(label).font(BODY).color(color(if armed {
                theme::danger()
            } else {
                theme::muted()
            })))
    }
}

pub(super) fn heading(label: &'static str) -> El {
    col().px(20.).h(40.).justify_center().child(
        text(label)
            .font(style(14., 600.))
            .color(color(theme::muted())),
    )
}

/// Shown where the composer would be: Channels are read-only here.
pub(super) fn read_only() -> El {
    row()
        .h(40.)
        .center()
        .child(muted("Channel posts are read-only in wasabi"))
}
