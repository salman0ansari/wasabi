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
            .child(div().absolute().right_4().top_2().child("Close  ×"))
    }
}

pub(super) fn inline(
    message: &Message,
    commands: &UnboundedSender<Command>,
    view: &WeakEntity<Wasabi>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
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
    let frame = div()
        .id(("photo", key.row as u64))
        .relative()
        .flex()
        .items_center()
        .justify_center()
        .w(px(if sticker { 144. } else { 288. }))
        .h(px(if sticker { 144. } else { 208. }))
        .max_w_full()
        .rounded_md()
        .overflow_hidden()
        .text_xs()
        .text_color(rgb(theme::muted()))
        .when(!sticker, |d| d.bg(rgb(theme::bg())))
        .children(picture.image.clone().map(|image| img(image).size_full()));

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
                    .text_color(rgb(theme::text()))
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
            move |_, _, cx| {
                state.update(cx, |picture, cx| picture.load(key, &commands, cx));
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
