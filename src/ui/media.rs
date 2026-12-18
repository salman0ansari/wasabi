//! Per-row state lives only while GPUI draws the message or the viewer holds it.

use std::sync::Arc;

use gpui::{
    App, Context, Entity, RenderImage, SharedString, Task, WeakEntity, Window, canvas, div, img,
    prelude::*, px, rgb, rgba,
};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

use super::{Wasabi, theme};
use crate::media::LoadError;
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

    fn load(&mut self, key: MediaKey, commands: &UnboundedSender<Command>, cx: &mut Context<Self>) {
        if self.request.is_some() {
            return;
        }
        self.release_image(cx);
        self.error = None;
        self.thumbnail = false;
        let (reply, result) = oneshot::channel();
        let _ = commands.send(Command::LoadMedia { key, reply });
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

pub(super) struct Viewer {
    album: Option<String>,
    key: MediaKey,
    picture: Entity<Picture>,
}

impl Viewer {
    pub fn once(key: MediaKey, preview: crate::media::Preview, cx: &mut Context<Wasabi>) -> Self {
        let picture = cx.new(|cx| {
            cx.on_release(Picture::release_image).detach();
            Picture {
                image: Some(Arc::new(RenderImage::new(preview.frames))),
                ..Default::default()
            }
        });
        Self {
            album: None,
            key,
            picture,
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
        viewport: gpui::Size<gpui::Pixels>,
        cx: &mut Context<Wasabi>,
    ) -> impl IntoElement {
        let picture = self.picture.read(cx);
        let image = picture.image.clone();
        let photos: Vec<_> = messages
            .iter()
            .filter(|m| {
                self.album.is_some()
                    && m.details.album == self.album
                    && m.sender_jid == self.key.sender
                    && m.kind == Kind::Image
                    && m.has_original
            })
            .collect();
        let index = photos
            .iter()
            .position(|m| m.row == self.key.row)
            .unwrap_or(0);
        let step = |label: &'static str, next: &Message| {
            let key = next.media_key();
            div()
                .id(label)
                .cursor_pointer()
                .px_3()
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    let Some(viewer) = this.viewer.as_mut() else {
                        return;
                    };
                    viewer.key = key.clone();
                    viewer.picture = cx.new(|cx| {
                        cx.on_release(Picture::release_image).detach();
                        let mut p = Picture::default();
                        p.load(key.clone(), &this.commands, cx);
                        p
                    });
                    cx.observe(&viewer.picture, |_, _, cx| cx.notify()).detach();
                    cx.notify();
                }))
        };
        div()
            .id("photo-viewer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(rgba(0x08090bef))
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
                let room_w = (f32::from(viewport.width) - 64.).max(1.);
                let room_h = (f32::from(viewport.height) - 64.).max(1.);
                let scale = (room_w / w).min(room_h / h).min(1.);
                img(image).w(px(w * scale)).h(px(h * scale))
            }))
            .when(photos.len() > 1, |d| {
                d.child(
                    div()
                        .absolute()
                        .bottom_2()
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .gap_3()
                        .child(step(
                            "‹ Previous",
                            photos[(index + photos.len() - 1) % photos.len()],
                        ))
                        .child(format!("{} / {}", index + 1, photos.len()))
                        .child(step("Next ›", photos[(index + 1) % photos.len()])),
                )
            })
            .when_some(
                messages.iter().find(|m| {
                    m.media_key() == self.key && matches!(m.kind, Kind::Image | Kind::Sticker)
                }),
                |d, m| {
                    let photo = m.clone();
                    d.child(
                        div()
                            .id("save-viewer")
                            .absolute()
                            .left_4()
                            .top_2()
                            .child("Save as…")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.get_file(&photo, true, cx);
                            })),
                    )
                },
            )
            .child(div().absolute().right_4().top_2().child("Close  ×"))
    }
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
                        let album = next.details.album.clone();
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
                                        let picture = cx.new(|cx| {
                                            cx.on_release(Picture::release_image).detach();
                                            let mut p = Picture::default();
                                            p.load(key.clone(), &this.commands, cx);
                                            p
                                        });
                                        cx.observe(&picture, |_, _, cx| cx.notify()).detach();
                                        this.viewer = Some(Viewer {
                                            key: key.clone(),
                                            album: album.clone(),
                                            picture,
                                        });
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
    let save_view = view.clone();
    let photo = message.clone();
    let frame = div()
        .id(("photo", key.row as u64))
        .on_mouse_down(gpui::MouseButton::Right, move |_, _, cx| {
            cx.stop_propagation();
            save_view
                .update(cx, |this, cx| this.get_file(&photo, true, cx))
                .ok();
        })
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
            img(image)
                .size_full()
                .rounded(px(10.))
                .when(bounds.is_some(), |d| d.object_fit(gpui::ObjectFit::Cover))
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
                    picture.load(key.clone(), &commands, cx);
                    cx.notify();
                });
            });
    }
    if picture.image.is_some() {
        let view = view.clone();
        let album = message.details.album.clone();
        return frame.cursor_pointer().on_click(move |_, window, cx| {
            view.update(cx, |this, cx| {
                this.viewer = Some(Viewer {
                    album: album.clone(),
                    key: key.clone(),
                    picture: state.clone(),
                });
                this.focus.focus(window, cx);
                cx.notify();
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
                    state.update(cx, |picture, cx| picture.load(key, &commands, cx));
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
