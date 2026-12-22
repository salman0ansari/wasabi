//! A profile photo, full size over the window. The small picture shows at
//! once, enlarged, until the full one arrives. That one is fetched the first
//! time and then kept on disk with the small one.
use rune::{Pixels, SurfaceFit, Transition};

use super::media::{Abort, Image};
use super::*;
use crate::wa::FullPhotoError;

pub(super) struct PhotoView {
    jid: String,
    name: String,
    small: Pixels,
    full: Full,
}

enum Full {
    /// Dropping the task cancels the fetch.
    Loading {
        _request: Option<Abort>,
    },
    Ready(Image),
    Missing(FullPhotoError),
}

impl Full {
    /// What to say under the picture while it isn't the full one.
    fn note(&self) -> Option<&'static str> {
        match self {
            Full::Loading { .. } | Full::Ready(_) => None,
            Full::Missing(FullPhotoError::Hidden) => {
                Some("The full photo is private or no longer there.")
            }
            Full::Missing(FullPhotoError::Failed) => Some("Couldn't load the full photo."),
        }
    }
}

impl Wasabi {
    /// A portrait that opens full size when pressed. Without a photo it's
    /// only a picture. `key` tells apart several of the same person.
    pub(super) fn photo_button(&self, key: String, jid: &str, name: &str, size: f32) -> El {
        let portrait = self.portrait(jid, name, size);
        if self.portraits.photo(jid).is_none() {
            return portrait;
        }
        let (jid, name) = (jid.to_owned(), name.to_owned());
        el().key(key)
            .size(size, size)
            .radius(size / 2.)
            .role("button")
            .label(format!("View photo of {name}"))
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover_brightness(0.9)
            .press_scale(0.97)
            .on_press(move |this: &mut Wasabi, tx: &mut Tx| this.view_portrait(&jid, &name, tx))
            .child(portrait)
    }

    pub(super) fn view_portrait(&mut self, jid: &str, name: &str, tx: &mut Tx) {
        let Some(small) = self.portraits.photo(jid) else {
            return;
        };
        let (reply, answer) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::FullPhoto {
            address: jid.to_owned(),
            reply,
        });
        let app = self.app.clone();
        let wanted = jid.to_owned();
        let request = Abort::spawn(async move {
            let answer = answer.await.unwrap_or(Err(FullPhotoError::Failed));
            app.update_if(move |this, _| {
                let Some(view) = this.photo.as_mut().filter(|v| v.jid == wanted) else {
                    return false;
                };
                view.full = match answer {
                    Ok(preview) => Image::new(preview)
                        .map_or(Full::Missing(FullPhotoError::Failed), Full::Ready),
                    Err(e) => Full::Missing(e),
                };
                true
            });
        });
        // Keys mustn't reach a field underneath.
        tx.blur();
        self.photo = Some(PhotoView {
            jid: jid.to_owned(),
            name: name.to_owned(),
            small,
            full: Full::Loading {
                _request: Some(request),
            },
        });
    }

    pub(super) fn close_photo(&mut self, tx: &mut Tx) {
        self.photo = None;
        self.focus_main(tx);
    }

    pub(super) fn photo_layer(&self) -> Option<El> {
        let view = self.photo.as_ref()?;
        let (width, height) = self.window.get();
        // Square room below the top bar, with a margin and space for a note.
        let side = (width - 96.).min(height - 64. - 112.).clamp(1., 640.);
        let pixels = match &view.full {
            Full::Ready(image) => &image.pixels,
            _ => &view.small,
        };
        let close = el()
            .key("photo-close")
            .size(40., 40.)
            .center()
            .radius(999.)
            .role("button")
            .label("Close photo")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .hover_fill(color(0xffffff).alpha(0.12))
            .press_scale(0.96)
            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_photo(tx))
            .child(icon(Icon::X, 24.).color(color(0xffffff)));
        let bar = row()
            .h(64.)
            .w_full()
            .px(16.)
            .center_y()
            .gap(12.)
            .child(self.portrait(&view.jid, &view.name, 40.))
            .child(
                text(view.name.clone())
                    .font(style(16., 500.))
                    .color(color(0xffffff))
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .child(close);
        let picture = el()
            .key("photo-full")
            .size(side, side)
            .label(format!("Photo of {}", view.name))
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .center()
            .pixels_fit(pixels, SurfaceFit::Fit)
            .when(matches!(view.full, Full::Loading { .. }), |d| {
                d.child(
                    el().size(64., 64.)
                        .key("photo-loading")
                        .radius(32.)
                        .center()
                        .fill(color(0x000000).alpha(0.5))
                        .transition(Transition::opacity())
                        .enter_delay(0.15)
                        .child(super::rt::spinner(34., color(0xffffff))),
                )
            });
        Some(
            col()
                .key("photo-view")
                .size(width, height)
                .fill(color(0x000000).alpha(0.92))
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_photo(tx))
                .transition(Transition::opacity())
                .child(bar)
                .child(
                    col()
                        .grow(1.)
                        .min_h(0.)
                        .w_full()
                        .center()
                        .gap(16.)
                        .child(picture)
                        .child(
                            // Kept when empty, so the picture doesn't move.
                            row().h(20.).child(
                                text(view.full.note().unwrap_or_default())
                                    .font(BODY)
                                    .color(color(0xffffff).alpha(0.7)),
                            ),
                        ),
                ),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_missing_photo_has_a_note() {
        assert_eq!(Full::Loading { _request: None }.note(), None);
        let hidden = Full::Missing(FullPhotoError::Hidden).note();
        let failed = Full::Missing(FullPhotoError::Failed).note();
        assert!(hidden.is_some() && failed.is_some() && hidden != failed);
    }
}
