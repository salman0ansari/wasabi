//! Per-row state lives only while GPUI draws the message or the viewer holds it.

use std::sync::Arc;

use gpui::{
    App, Context, Entity, RenderImage, SharedString, Task, WeakEntity, Window, canvas, div, img,
    prelude::*, px, rgb, rgba,
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::{Wasabi, theme};
use crate::media::{Fit, LoadError};
use crate::model::{Kind, MediaKey, Message};
use crate::wa::Command;

#[derive(Default)]
struct Picture {
    request: Option<Task<()>>,
    image: Option<Arc<RenderImage>>,
    thumbnail: bool,
    error: Option<LoadError>,
}

impl Picture {
    fn release_image(&mut self, cx: &mut App) {
        if let Some(image) = self.image.take() {
            cx.drop_image(image, None);
        }
    }

    fn load(
        &mut self,
        key: MediaKey,
        fit: Fit,
        commands: &UnboundedSender<Command>,
        cx: &mut Context<Self>,
    ) {
        if self.request.is_some() {
            return;
        }
        self.release_image(cx);
        self.error = None;
        self.thumbnail = false;
        let (reply, result) = oneshot::channel();
        let _ = commands.send(Command::LoadMedia { key, fit, reply });
        self.request = Some(cx.spawn(async move |this, cx| {
            let result = result.await.unwrap_or(Err(LoadError::Retry));
            this.update(cx, |this, cx| {
                this.request = None;
                match result {
                    Ok(preview) => {
                        this.thumbnail = preview.thumbnail;
                        this.image = Some(Arc::new(RenderImage::new(preview.frames)));
                    }
                    Err(error) => this.error = Some(error),
                }
                cx.notify();
            })
            .ok();
        }));
    }
}

/// A photo shown on its own, fitted to the space it's given.
pub(super) struct Photo(Entity<Picture>);

impl Photo {
    pub fn load(key: MediaKey, commands: &UnboundedSender<Command>, cx: &mut App) -> Self {
        Self(cx.new(|cx| {
            cx.on_release(Picture::release_image).detach();
            let mut p = Picture::default();
            p.load(key, Fit::Full, commands, cx);
            p
        }))
    }

    /// Redraw `view` when the photo arrives.
    pub fn observe(&self, cx: &mut Context<Wasabi>) {
        cx.observe(&self.0, |_, _, cx| cx.notify()).detach();
    }

    /// Fitted inside `room` (width, height), never enlarged.
    pub fn render(&self, room: (f32, f32), cx: &App) -> gpui::AnyElement {
        let picture = self.0.read(cx);
        match picture.image.clone() {
            Some(image) => {
                let size = image.size(0);
                let (w, h) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
                let scale = (room.0 / w).min(room.1 / h).min(1.);
                img(image)
                    .w(px(w * scale))
                    .h(px(h * scale))
                    .rounded_lg()
                    .into_any_element()
            }
            None => super::centered(if picture.error.is_some() {
                "Photo unavailable"
            } else {
                "Loading…"
            })
            .into_any_element(),
        }
    }
}

pub(super) struct Viewer {
    key: MediaKey,
    picture: Entity<Picture>,
    /// The smaller copy from the chat, shown until the full one is ready.
    /// Owned by the bubble, so the viewer never frees it.
    placeholder: Option<Arc<RenderImage>>,
    zoom: Zoom,
    /// The thumbnail strip, kept while stepping so it doesn't jump back.
    strip: gpui::ScrollHandle,
    /// Bring the current thumbnail into view on the next draw.
    reveal: std::cell::Cell<bool>,
}

/// Height of the thumbnail strip along the bottom of the viewer.
const STRIP: f32 = 100.;
/// Side of a thumbnail in the strip.
const THUMB: f32 = 56.;

#[derive(Default)]
struct Zoom {
    active: bool,
    // Focal point in photo coordinates, relative to the centre.
    focus: (f32, f32),
    progress: super::motion::Transition,
}

impl Wasabi {
    pub(super) fn viewer_messages(&self, viewer: &Viewer) -> &[Message] {
        self.thread
            .as_ref()
            .filter(|t| viewer.still_present(&t.messages))
            .map_or(self.info.items.as_slice(), |t| t.messages.as_slice())
    }

    pub(super) fn step_photo(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(viewer) = self.viewer.as_ref() else {
            return;
        };
        let photos = chat_photos(self.viewer_messages(viewer), &viewer.key);
        let Some(index) = photos.iter().position(|m| m.row == viewer.key.row) else {
            return;
        };
        let n = photos.len();
        if n < 2 {
            return;
        }
        let next = if forward {
            (index + 1) % n
        } else {
            (index + n - 1) % n
        };
        let key = photos[next].media_key();
        self.open_photo(key, cx);
    }

    fn open_photo(&mut self, key: MediaKey, cx: &mut Context<Self>) {
        self.open_photo_over(key, None, cx);
    }

    /// Open the viewer on a photo at full size, showing `placeholder` while
    /// it loads.
    fn open_photo_over(
        &mut self,
        key: MediaKey,
        placeholder: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        let picture = cx.new(|cx| {
            cx.on_release(Picture::release_image).detach();
            let mut p = Picture::default();
            p.load(key.clone(), Fit::Full, &self.commands, cx);
            p
        });
        cx.observe(&picture, |_, _, cx| cx.notify()).detach();
        let strip = self.viewer.take().map(|v| v.strip).unwrap_or_default();
        self.viewer = Some(Viewer {
            key,
            picture,
            placeholder,
            zoom: Zoom::default(),
            strip,
            reveal: true.into(),
        });
        cx.notify();
    }
}

/// The photos the viewer steps through: every photo and sticker of the
/// open chat that has its original, in chat order.
///
/// A thread includes rows retained as placeholders by plugins. Do not
/// expose their originals through the previous and next photo controls.
fn chat_photos<'a>(messages: &'a [Message], key: &MediaKey) -> Vec<&'a Message> {
    let mut photos: Vec<_> = messages
        .iter()
        .filter(|m| {
            m.chat_jid == key.chat
                && matches!(m.kind, Kind::Image | Kind::Sticker)
                && m.has_original
                && !m
                    .plugin
                    .as_ref()
                    .is_some_and(|p| p.hidden_by.is_some() || p.replaced.is_some())
        })
        .collect();
    // The gallery reads newest first, the conversation oldest first.
    photos.sort_unstable_by_key(|m| (m.ts, m.row));
    photos
}

impl Viewer {
    pub(super) fn advance(&mut self, window: &Window, cx: &App) {
        self.zoom.progress.panel(self.zoom.active, window, cx);
    }

    pub fn once(key: MediaKey, preview: crate::media::Preview, cx: &mut Context<Wasabi>) -> Self {
        let picture = cx.new(|cx| {
            cx.on_release(Picture::release_image).detach();
            Picture {
                image: Some(Arc::new(RenderImage::new(preview.frames))),
                ..Default::default()
            }
        });
        Self {
            zoom: Zoom::default(),
            key,
            picture,
            placeholder: None,
            strip: Default::default(),
            reveal: false.into(),
        }
    }
    pub fn still_present(&self, messages: &[Message]) -> bool {
        messages.iter().any(|m| {
            m.row == self.key.row
                && matches!(m.kind, Kind::Image | Kind::Sticker | Kind::ViewOnce)
                && m.media_key() == self.key
        })
    }

    pub fn render(
        &self,
        messages: &[Message],
        commands: &UnboundedSender<Command>,
        window: &mut Window,
        cx: &mut Context<Wasabi>,
    ) -> impl IntoElement {
        use gpui::AnimationExt;
        let viewport = window.viewport_size();
        let photos = chat_photos(messages, &self.key);
        // View-once photos aren't in the list, so they get no strip.
        let index = photos.iter().position(|m| m.row == self.key.row);
        let strip = index.map(|index| self.strip(&photos, index, commands, window, cx));
        let strip_h = if strip.is_some() { STRIP } else { 0. };
        let picture = self.picture.read(cx);
        let image = picture.image.clone().or_else(|| self.placeholder.clone());
        let current = messages.iter().find(|m| m.media_key() == self.key).cloned();
        div()
            .id("photo-viewer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgb(0x0b0c0e))
            .text_color(rgb(0xffffff))
            .p_8()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, window, cx| this.cancel(window, cx)))
            .when(image.is_none(), |d| {
                d.child(super::centered(if picture.error.is_some() {
                    "Photo unavailable"
                } else {
                    "Loading…"
                }))
            })
            // Fit the whole photo in the window, keeping its shape.
            .children(image.map(|image| {
                let size = image.size(0);
                let (w, h) = (size.width.0.max(1) as f32, size.height.0.max(1) as f32);
                // Room left inside the padding, never enlarged past the original.
                let room_w = (f32::from(viewport.width) - 160.).max(1.);
                // Between the 64 px top bar and the strip, with a margin.
                let room_h = (f32::from(viewport.height) - 64. - strip_h - 48.).max(1.);
                let scale = (room_w / w).min(room_h / h).min(1.);
                let (w, h) = (w * scale, h * scale);
                let t = self.zoom.progress.value;
                let (x, y) = self.zoom.focus;
                let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
                // The middle of the room between the bar and the strip.
                let cy = (vh + 64. - strip_h) * 0.5;
                let row = self.key.row;
                div()
                    .id("zoom-photo")
                    .absolute()
                    .left(px((vw - w * (1. + t)) * 0.5 - x * t * w))
                    .top(px(cy - h * (1. + t) * 0.5 - y * t * h))
                    .w(px(w * (1. + t)))
                    .h(px(h * (1. + t)))
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(cx.listener(move |this, event: &gpui::ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if let Some(viewer) = this.viewer.as_mut() {
                            if !viewer.zoom.active {
                                let p = event.position();
                                viewer.zoom.focus = (
                                    ((f32::from(p.x) - vw * 0.5) / w).clamp(-0.5, 0.5),
                                    ((f32::from(p.y) - cy) / h).clamp(-0.5, 0.5),
                                );
                            }
                            viewer.zoom.active = !viewer.zoom.active;
                            cx.notify();
                        }
                    }))
                    .child(img(image).with_animation(
                        ("show-photo", row as u64),
                        super::motion::BUTTON.animation(),
                        move |d, p| {
                            let factor = (1. + t) * (0.92 + 0.08 * p);
                            d.w(px(w * factor)).h(px(h * factor)).opacity(p)
                        },
                    ))
            }))
            .when(photos.len() > 1 && index.is_some(), |d| {
                d.child(step_button(false, cx)).child(step_button(true, cx))
            })
            // Slides up from below the window, as on WhatsApp.
            .children(strip.map(|strip| {
                strip.with_animation("viewer-strip", super::motion::SLIDE.animation(), |d, t| {
                    d.bottom(px(-STRIP * (1. - t))).opacity(t)
                })
            }))
            .child(top_bar(current, cx).with_animation(
                "viewer-bar",
                super::motion::SLIDE.animation(),
                |d, t| d.top(px(-64. * (1. - t))).opacity(t),
            ))
            .with_animation("viewer-in", super::motion::SLIDE.animation(), |d, t| {
                d.opacity(t)
            })
    }
}

impl Viewer {
    /// The chat's photos along the bottom, the current one outlined.
    fn strip(
        &self,
        photos: &[&Message],
        index: usize,
        commands: &UnboundedSender<Command>,
        window: &mut Window,
        cx: &mut Context<Wasabi>,
    ) -> gpui::Div {
        if self.reveal.replace(false) {
            self.strip.scroll_to_item(index);
        }
        let thumbs: Vec<_> = photos
            .iter()
            .enumerate()
            .map(|(i, m)| thumb(m, i == index, commands, window, cx))
            .collect();
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom_0()
            .h(px(STRIP))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("viewer-strip")
                    .max_w_full()
                    .h_full()
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_2()
                    .overflow_x_scroll()
                    .track_scroll(&self.strip)
                    .children(thumbs),
            )
    }
}

/// One photo in the viewer's strip. Loads only once drawn on screen, at
/// bubble size, and is freed when the viewer closes.
fn thumb(
    message: &Message,
    current: bool,
    commands: &UnboundedSender<Command>,
    window: &mut Window,
    cx: &mut Context<Wasabi>,
) -> gpui::Stateful<gpui::Div> {
    let key = message.media_key();
    let state = window.use_keyed_state(
        (SharedString::from("viewer-thumb"), key.row as usize),
        cx,
        |_, cx: &mut Context<Picture>| {
            cx.on_release(Picture::release_image).detach();
            Picture::default()
        },
    );
    let image = state.read(cx).image.clone();
    let loading = image.is_none() && state.read(cx).error.is_none();
    let commands = commands.clone();
    let open = key.clone();
    div()
        .id(("viewer-thumb", key.row as u64))
        .relative()
        .flex_none()
        .size(px(THUMB))
        .rounded_md()
        .overflow_hidden()
        .bg(rgba(0xffffff14))
        .border_2()
        .border_color(if current {
            rgb(theme::accent()).into()
        } else {
            gpui::transparent_black()
        })
        .cursor_pointer()
        .when(!current, |d| d.opacity(0.7).hover(|s| s.opacity(1.)))
        .children(image.map(|image| img(image).size_full().object_fit(gpui::ObjectFit::Cover)))
        .when(loading, |d| {
            d.child(
                canvas(
                    move |bounds, window, cx| {
                        if bounds.intersects(&window.content_mask().bounds) {
                            state.update(cx, |picture, cx| {
                                picture.load(key, Fit::Bubble, &commands, cx)
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
        })
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.open_photo(open.clone(), cx);
        }))
}

/// The viewer's top bar: who sent the photo and when, and what can be
/// done with it.
fn top_bar(m: Option<Message>, cx: &mut Context<Wasabi>) -> gpui::Div {
    let mut bar = div()
        .absolute()
        .left_0()
        .right_0()
        .h(px(64.))
        .px_5()
        .flex()
        .items_center()
        .justify_between();
    let Some(m) = m else {
        return bar.child(div()).child(close_button(cx));
    };
    let author = if m.from_me {
        "You".to_owned()
    } else {
        m.sender_name
            .clone()
            .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid))
    };
    let when = chrono::DateTime::from_timestamp(m.ts, 0)
        .map(|t| {
            t.with_timezone(&chrono::Local)
                .format("%d/%m/%Y at %H:%M")
                .to_string()
        })
        .unwrap_or_default();
    bar = bar.child(
        div()
            .flex()
            .flex_col()
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(author))
            .child(div().text_xs().text_color(rgba(0xffffffa6)).child(when)),
    );
    // View-once photos are only looked at.
    let kept = matches!(m.kind, Kind::Image | Kind::Sticker);
    let action = |id: &'static str, name: super::Icon| {
        div()
            .id(id)
            .size(px(40.))
            .rounded_full()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .hover(|s| s.bg(rgba(0xffffff1f)))
            .child(super::icon(name, 21.).text_color(rgb(0xffffff)))
    };
    let (reply, forward, save) = (m.clone(), m.clone(), m);
    bar.child(
        div()
            .flex()
            .gap_1()
            .when(kept, |d| {
                d.child(
                    action("viewer-reply", super::Icon::Reply).on_click(cx.listener(
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.viewer = None;
                            this.start_reply(reply.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    action("viewer-forward", super::Icon::Forward).on_click(cx.listener(
                        move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.viewer = None;
                            this.start_forward(forward.clone(), window, cx);
                        },
                    )),
                )
                .child(
                    action("viewer-save", super::Icon::Download).on_click(cx.listener(
                        move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.get_file(&save, true, cx);
                        },
                    )),
                )
            })
            .child(close_button(cx)),
    )
}

fn close_button(cx: &mut Context<Wasabi>) -> impl IntoElement {
    div()
        .id("viewer-close")
        .size(px(40.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(|s| s.bg(rgba(0xffffff1f)))
        .child(super::icon(super::Icon::X, 22.).text_color(rgb(0xffffff)))
        .on_click(cx.listener(|this, _, window, cx| {
            cx.stop_propagation();
            this.cancel(window, cx);
        }))
}

/// A round arrow on the side of the viewer, to the previous or next photo.
fn step_button(forward: bool, cx: &mut Context<Wasabi>) -> impl IntoElement {
    let arrow = super::icon(super::Icon::ChevronRight, 24.).text_color(rgb(0xffffff));
    let arrow = if forward {
        arrow
    } else {
        arrow.with_transformation(gpui::Transformation::rotate(gpui::radians(
            std::f32::consts::PI,
        )))
    };
    div()
        .id(if forward {
            "viewer-next"
        } else {
            "viewer-previous"
        })
        .absolute()
        .top(gpui::relative(0.5))
        .mt(px(-22.))
        .when(forward, |d| d.right_5())
        .when(!forward, |d| d.left_5())
        .size(px(44.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .bg(rgba(0xffffff14))
        .hover(|s| s.bg(rgba(0xffffff2e)))
        .child(arrow)
        .on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.step_photo(forward, cx);
        }))
}

/// Find the visible tile for an album header or a collapsed photo.
pub(super) fn visible_row(messages: &[Message], row: i64) -> Option<usize> {
    let mut ix = messages.iter().position(|m| m.row == row)?;
    while album_run(messages, ix).is_none() {
        if messages[ix].kind == Kind::Album {
            return Some(ix + 1);
        }
        ix = ix.checked_sub(1)?;
    }
    Some(ix)
}

/// Only collapse uncomplicated consecutive photos. Keep failed sends,
/// additional captions, reactions and plugin decisions individually reachable.
pub(super) fn album_run(messages: &[Message], at: usize) -> Option<&[Message]> {
    let m = &messages[at];
    let eligible = |m: &Message| {
        m.kind == Kind::Image
            && m.has_original
            && m.details.album.is_some()
            && m.plugin.is_none()
            && !matches!(
                m.status,
                crate::model::Status::Unknown | crate::model::Status::Failed
            )
    };
    if m.kind == Kind::Album
        && m.reactions.is_empty()
        && m.plugin.is_none()
        && !matches!(
            m.status,
            crate::model::Status::Unknown | crate::model::Status::Failed
        )
        && messages.get(at + 1).is_some_and(|n| {
            eligible(n)
                && n.sender_jid == m.sender_jid
                && n.details.album.as_ref() == Some(&m.msg_id)
        })
    {
        return None;
    }
    if !eligible(m) {
        return Some(&[]);
    }
    let same = |n: &Message| {
        eligible(n) && n.sender_jid == m.sender_jid && n.details.album == m.details.album
    };
    let extra = |n: &Message| {
        n.body.as_deref().unwrap_or_default().is_empty()
            && n.quote.is_none()
            && n.reactions.is_empty()
    };
    if at > 0 && same(&messages[at - 1]) && extra(m) {
        return None;
    }
    let len = 1 + messages[at + 1..]
        .iter()
        .take_while(|n| same(n) && extra(n))
        .count();
    Some(if len > 1 {
        &messages[at..at + len]
    } else {
        &[]
    })
}

pub(super) fn collage(
    items: &[Message],
    width: f32,
    row: &super::Row<'_>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let height = (width * 0.8).round();
    let first = ((width - 2.) * if items.len() == 2 { 0.5 } else { 0.60 }).round();
    let side = width - first - 2.;
    let half = (height - 2.) / 2.;
    let mut tile_at = |index: usize, w: f32, h: f32| {
        tile(
            &items[index],
            Some((w, h)),
            row.commands,
            row.view,
            window,
            cx,
        )
    };
    let left = tile_at(0, first, height);
    let right = tile_at(1, side, if items.len() == 2 { height } else { half });
    div()
        .flex()
        .gap(px(2.))
        .w(px(width))
        .h(px(height))
        .child(left)
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(right)
                .when(items.len() > 2, |d| {
                    let mut last = tile_at(2, side, half);
                    if let Some(next) = items.get(3) {
                        let key = next.media_key();
                        let view = row.view.clone();
                        last = last.child(
                            div()
                                .id(("more-photos", key.row as u64))
                                .absolute()
                                .inset_0()
                                .rounded(px(10.))
                                .bg(rgba(0x00000088))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xl()
                                .text_color(rgb(0xffffff))
                                .cursor_pointer()
                                .child(format!("+{}", items.len() - 3))
                                .on_click(move |_, w, cx| {
                                    cx.stop_propagation();
                                    view.update(cx, |this, cx| {
                                        this.open_photo(key.clone(), cx);
                                        this.focus.focus(w, cx);
                                        cx.notify();
                                    })
                                    .ok();
                                }),
                        );
                    }
                    d.child(last)
                }),
        )
}

pub(super) fn tile(
    message: &Message,
    bounds: Option<(f32, f32)>,
    commands: &UnboundedSender<Command>,
    view: &WeakEntity<Wasabi>,
    window: &mut Window,
    cx: &mut App,
) -> gpui::Stateful<gpui::Div> {
    let key = message.media_key();
    let state = window.use_keyed_state(
        (SharedString::from(key.id.clone()), key.row as usize),
        cx,
        |_, cx: &mut Context<Picture>| {
            cx.on_release(Picture::release_image).detach();
            Picture::default()
        },
    );
    let picture = state.read(cx);
    let sticker = message.kind == Kind::Sticker;
    // Reserve the same space during loading, on failure and after decoding.
    let (width, height) = bounds.unwrap_or(if sticker { (144., 144.) } else { (288., 208.) });
    // Right-click falls through to the message menu, which has Download.
    let frame = div()
        .id(("photo", key.row as u64))
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .max_w_full()
        .rounded_md()
        .overflow_hidden()
        .text_xs()
        .text_color(rgb(theme::muted()))
        .when(!sticker, |d| d.bg(rgb(theme::bg())))
        .children(picture.image.clone().map(|image| {
            use gpui::AnimationExt;
            // Fades in once decoded, as WhatsApp's photos do.
            div()
                .size_full()
                .child(
                    img(image)
                        .size_full()
                        .rounded(px(10.))
                        .when(bounds.is_some(), |d| d.object_fit(gpui::ObjectFit::Cover)),
                )
                .with_animation(
                    ("photo-in", key.row as u64),
                    gpui::Animation::new(std::time::Duration::from_millis(300))
                        .with_easing(gpui::ease_out_quint()),
                    |d, t| d.opacity(t),
                )
        }));

    if picture.error == Some(LoadError::Unavailable) {
        return frame.child(format!("{} unavailable", message.kind.label()));
    }
    let commands = commands.clone();
    if picture.thumbnail || picture.error == Some(LoadError::Retry) {
        let label = if picture.thumbnail {
            "Preview · Retry"
        } else {
            "Couldn't load · Retry"
        };
        return frame
            .cursor_pointer()
            .child(
                div()
                    .absolute()
                    .bottom_1()
                    .rounded_md()
                    .bg(rgba(0x101216df))
                    .text_color(rgb(0xffffff))
                    .px_2()
                    .py_1()
                    .child(label),
            )
            .on_click(move |_, _, cx| {
                state.update(cx, |picture, cx| {
                    picture.load(key.clone(), Fit::Bubble, &commands, cx);
                    cx.notify();
                });
            });
    }
    if picture.image.is_some() {
        let view = view.clone();
        return frame.cursor_pointer().on_click(move |_, window, cx| {
            let placeholder = state.read(cx).image.clone();
            view.update(cx, |this, cx| {
                this.open_photo_over(key.clone(), placeholder, cx);
                this.focus.focus(window, cx);
            })
            .ok();
        });
    }

    // List layout measures extra rows outside the viewport. Only painted
    // rows start a download. Dropping the state drops the waiting task.
    frame.child("Loading…").child(
        canvas(
            move |bounds, window, cx| {
                if bounds.intersects(&window.content_mask().bounds) {
                    state.update(cx, |picture, cx| {
                        picture.load(key, Fit::Bubble, &commands, cx)
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .inset_0(),
    )
}

pub(super) fn link_card(
    row: i64,
    link: &crate::model::LinkCard,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let url = link.url.clone();
    let mut card = div()
        .id(("link-card", row as u64))
        .cursor_pointer()
        .flex()
        .items_center()
        .gap_2()
        .px_2()
        .py_2()
        .rounded_md()
        .bg(rgba(0x00000040))
        .w(px(314.))
        .max_w_full()
        .on_click(move |_, _, cx| cx.open_url(&url));
    if let Some(bytes) = &link.thumbnail {
        let picture = window.use_keyed_state(
            (SharedString::from(link.url.clone()), row as usize),
            cx,
            |_, cx: &mut Context<Picture>| {
                cx.on_release(Picture::release_image).detach();
                let bytes = bytes.clone();
                let request = cx.spawn(async move |this, cx| {
                    let decoded = cx
                        .background_executor()
                        .spawn(async move {
                            crate::media::decode(&bytes)
                                .map(|p| crate::media::Preview::new(p, true))
                        })
                        .await;
                    if let Some(preview) = decoded {
                        this.update(cx, |p, cx| {
                            p.image = Some(Arc::new(RenderImage::new(preview.frames)));
                            cx.notify();
                        })
                        .ok();
                    }
                });
                Picture {
                    request: Some(request),
                    ..Default::default()
                }
            },
        );
        card = card.child(
            div().size(px(56.)).flex_shrink_0().children(
                picture
                    .read(cx)
                    .image
                    .clone()
                    .map(|image| img(image).size_full()),
            ),
        );
    }
    card.child(
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap_0p5()
            .when(!link.title.is_empty(), |d| {
                d.child(
                    div()
                        .truncate()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(link.title.clone()),
                )
            })
            .when(!link.description.is_empty(), |d| {
                d.child(
                    div()
                        .truncate()
                        .text_xs()
                        .text_color(rgb(theme::muted()))
                        .child(link.description.clone()),
                )
            })
            .child(
                div()
                    .truncate()
                    .text_xs()
                    .text_color(rgb(theme::link()))
                    .child(link.host.clone()),
            ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Details, PluginView, Reaction, Status};

    fn photo(row: i64) -> Message {
        Message {
            row,
            chat_jid: "group".into(),
            sender_jid: "sender".into(),
            sender_name: None,
            from_me: false,
            msg_id: row.to_string(),
            ts: 10,
            kind: Kind::Image,
            has_original: true,
            starred: false,
            pinned: false,
            details: Details {
                album: Some("trip".into()),
                ..Default::default()
            },
            body: None,
            edited: false,
            status: Status::Delivered,
            quote: None,
            reactions: vec![],
            forwarded: false,
            poll: None,
            plugin: None,
        }
    }

    #[test]
    fn steps_through_the_chat_photos_in_order_from_both_sources() {
        let mut messages: Vec<_> = (1..=7).map(photo).collect();
        messages[1].plugin = Some(PluginView {
            hidden_by: Some("Hide".into()),
            ..Default::default()
        });
        messages[2].plugin = Some(PluginView {
            replaced: Some(("Other".into(), "Filter".into())),
            ..Default::default()
        });
        messages[3].kind = Kind::ViewOnce;
        // Other senders' photos, stickers and photos outside an album count.
        messages[4].sender_jid = "other".into();
        messages[4].kind = Kind::Sticker;
        messages[4].details.album = None;
        messages[5].has_original = false;
        messages.push(photo(8));
        messages[7].chat_jid = "elsewhere".into();
        let key = messages[0].media_key();
        for _ in 0..2 {
            let visible = chat_photos(&messages, &key);
            assert_eq!(visible.iter().map(|m| m.row).collect::<Vec<_>>(), [1, 5, 7]);
            messages.reverse();
        }
    }

    #[test]
    fn jumps_to_album_headers_and_children_land_on_the_visible_tile() {
        let mut messages: Vec<_> = (1..=4).map(photo).collect();
        messages[0].kind = Kind::Album;
        messages[0].msg_id = "trip".into();
        assert_eq!(visible_row(&messages, 1), Some(1));
        assert_eq!(visible_row(&messages, 4), Some(1));
        messages[2].body = Some("Another caption".into());
        assert_eq!(visible_row(&messages, 4), Some(2));
        assert_eq!(visible_row(&messages, 5), None);
    }

    #[test]
    fn collages_keep_captions_reactions_and_retry_controls_accessible() {
        let mut messages: Vec<_> = (1..=6).map(photo).collect();
        messages[0].body = Some("Check out these views!".into());
        messages[2].reactions.push(Reaction {
            emoji: "❤️".into(),
            count: 3,
            mine: false,
        });
        messages[4].status = Status::Failed;
        messages[5].body = Some("Next stop".into());
        assert_eq!(album_run(&messages, 0), Some(&messages[..2]));
        assert_eq!(album_run(&messages, 1), None);
        assert_eq!(album_run(&messages, 2), Some(&messages[2..4]));
        assert_eq!(album_run(&messages, 3), None);
        assert!(album_run(&messages, 4).unwrap().is_empty());
        assert!(album_run(&messages, 5).unwrap().is_empty());
    }
}
