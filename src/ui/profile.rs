//! Our photo, name and About, each changed only on an explicit click.

use std::io::Read;
use std::path::Path;

use image::ImageEncoder;
use rune::{El, FileDialogOptions, SurfaceFit, Tx, col, el, row, text};

use super::media::Image;
use super::prefs::{Confirm, Load};
use super::rt::{BODY, SMALL, TextField, When, color, field_box, pill_button, round_button, style};
use super::{Icon, Wasabi, icon, muted, theme};
use crate::model::Link;
use crate::wa::account::Request;

/// The longest name and About WhatsApp takes, in characters.
const NAME_MAX: usize = 25;
const ABOUT_MAX: usize = 139;

/// The side of the square photo sent to WhatsApp.
const PHOTO: u32 = 640;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Name,
    About,
}

impl Field {
    fn label(self) -> &'static str {
        match self {
            Field::Name => "Your name",
            Field::About => "About",
        }
    }

    fn max(self) -> usize {
        match self {
            Field::Name => NAME_MAX,
            Field::About => ABOUT_MAX,
        }
    }

    /// Why this text can't be saved.
    fn refuses(self, text: &str) -> Option<&'static str> {
        if text.chars().count() > self.max() {
            Some("Too long.")
        } else if self == Field::Name && text.is_empty() {
            Some("Your name can't be empty.")
        } else {
            None
        }
    }
}

#[derive(Default)]
enum Photo {
    #[default]
    Unchanged,
    /// The file dialog is open or its file is being read.
    Picking,
    /// Waiting for Save.
    Chosen(Vec<u8>, Box<Image>),
    Saving,
}

pub(super) struct State {
    pub about: Load<String>,
    pub input: TextField,
    editing: Option<Field>,
    saving: bool,
    photo: Photo,
    problem: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        State {
            about: Load::Idle,
            input: TextField::new("settings-edit", "Type here"),
            editing: None,
            saving: false,
            photo: Photo::Unchanged,
            problem: None,
        }
    }
}

impl Wasabi {
    pub(super) fn load_about(&mut self) {
        // What was read before stays up while it's read again.
        if !matches!(self.prefs.profile.about, Load::Ready(_)) {
            self.prefs.profile.about = Load::Loading;
        }
        self.ask_account(Request::About, |this, answer, _tx| {
            this.prefs.profile.about = match answer {
                Ok(about) => Load::Ready(about),
                Err(e) => Load::Failed(e),
            };
        });
    }

    /// Drop an edit or a chosen photo. True if there was one.
    pub(super) fn leave_profile(&mut self) -> bool {
        let state = &mut self.prefs.profile;
        state.problem = None;
        let edited = state.editing.take().is_some();
        let chosen = matches!(state.photo, Photo::Chosen(..));
        if chosen {
            state.photo = Photo::Unchanged;
        }
        edited || chosen
    }

    fn edit_field(&mut self, field: Field, tx: &mut Tx) {
        let now = match field {
            Field::Name => self.own_name.clone().unwrap_or_default(),
            Field::About => match &self.prefs.profile.about {
                Load::Ready(about) => about.clone(),
                // Never write over an About we haven't seen.
                _ => return,
            },
        };
        let state = &mut self.prefs.profile;
        state.input.set(&now);
        state.editing = Some(field);
        state.problem = None;
        tx.focus_when_shown(state.input.key, false);
    }

    /// The check button, or Enter.
    pub(super) fn save_profile_field(&mut self, tx: &mut Tx) {
        let state = &mut self.prefs.profile;
        let Some(field) = state.editing else { return };
        let new = state.input.text().trim().to_owned();
        if state.saving || field.refuses(&new).is_some() {
            return;
        }
        state.saving = true;
        state.problem = None;
        tx.blur();
        let sent = new.clone();
        self.ask_account(
            move |reply| match field {
                Field::Name => Request::SetName(sent, reply),
                Field::About => Request::SetAbout(sent, reply),
            },
            move |this, answer, _tx| {
                this.prefs.profile.saving = false;
                match answer {
                    Ok(()) => {
                        if this.prefs.profile.editing == Some(field) {
                            this.prefs.profile.editing = None;
                        }
                        match field {
                            Field::Name => {
                                this.own_name = Some(new.clone());
                                let _ = this
                                    .commands
                                    .send(crate::wa::Command::Account(Request::RememberName(new)));
                            }
                            Field::About => this.prefs.profile.about = Load::Ready(new),
                        }
                    }
                    Err(e) => this.prefs.profile.problem = Some(e),
                }
            },
        );
    }

    fn pick_photo(&mut self, tx: &mut Tx) {
        self.prefs.confirm = None;
        self.prefs.profile.photo = Photo::Picking;
        self.prefs.profile.problem = None;
        let options = FileDialogOptions {
            title: "Profile photo".into(),
            confirm_label: Some("Choose".into()),
            filters: vec![(
                "Photos".into(),
                ["jpg", "jpeg", "png", "webp"].map(Into::into).into(),
            )],
            ..Default::default()
        };
        tx.open_file(options, |s: &mut Wasabi, result, _tx| {
            if !matches!(s.prefs.profile.photo, Photo::Picking) {
                return;
            }
            s.prefs.profile.photo = Photo::Unchanged;
            match result {
                Ok(Some(path)) => s.read_photo(path),
                Ok(None) => {}
                Err(_) => {
                    s.prefs.profile.problem = Some("Could not open the desktop file picker.".into())
                }
            }
        });
    }

    fn read_photo(&mut self, path: std::path::PathBuf) {
        self.prefs.profile.photo = Photo::Picking;
        self.work(
            move || read_square(&path),
            |this, square, _tx| {
                if !matches!(this.prefs.profile.photo, Photo::Picking) {
                    return;
                }
                let shown = square.and_then(|jpeg| {
                    let image = Image::new(crate::media::Preview::decode(&jpeg)?)?;
                    Some(Photo::Chosen(jpeg, Box::new(image)))
                });
                if shown.is_none() {
                    this.prefs.profile.problem = Some("That file isn't a usable photo.".into());
                }
                this.prefs.profile.photo = shown.unwrap_or_default();
            },
        )
        .detach();
    }

    /// Send the chosen photo, or remove ours.
    fn save_photo(&mut self, photo: Option<Vec<u8>>) {
        self.prefs.confirm = None;
        self.prefs.profile.problem = None;
        let kept = std::mem::replace(&mut self.prefs.profile.photo, Photo::Saving);
        self.ask_account(
            |reply| Request::SetPhoto(photo, reply),
            |this, answer, _tx| match answer {
                Ok(()) => {
                    this.prefs.profile.photo = Photo::Unchanged;
                    this.portraits.clear();
                    this.portraits.set_online(this.link == Link::Online);
                }
                Err(e) => {
                    // Still chosen, to try again.
                    this.prefs.profile.photo = kept;
                    this.prefs.profile.problem = Some(e);
                }
            },
        );
    }

    pub(super) fn profile_page(&self) -> El {
        let state = &self.prefs.profile;
        let number = self.own_jid.as_deref().map(crate::store::display_jid);
        col()
            .child(self.photo_block())
            .when_some(state.problem.clone(), |d, problem| {
                d.child(
                    col().px(20.).pb(8.).child(
                        text(problem)
                            .font(BODY)
                            .color(color(theme::danger()))
                            .wrap(),
                    ),
                )
            })
            .child(self.field(Field::Name, self.own_name.clone().unwrap_or_default()))
            .child(match &state.about {
                Load::Ready(about) => self.field(Field::About, about.clone()),
                Load::Failed(e) => col()
                    .px(20.)
                    .py(10.)
                    .gap(8.)
                    .child(label(Field::About.label()))
                    .child(muted(format!("Couldn't load. {e}")).wrap())
                    .child(
                        row().child(
                            pill_button("about-retry", "Retry", None)
                                .on_press(|s: &mut Wasabi| s.load_about()),
                        ),
                    ),
                _ => col()
                    .px(20.)
                    .py(10.)
                    .gap(4.)
                    .child(label(Field::About.label()))
                    .child(super::rt::loading()),
            })
            .when_some(number, |d, number| {
                d.child(
                    row()
                        .px(20.)
                        .py(16.)
                        .gap(20.)
                        .center_y()
                        .child(icon(Icon::Phone, 20.))
                        .child(
                            text(number)
                                .font(style(16., 400.))
                                .color(color(theme::text())),
                        ),
                )
            })
    }

    fn photo_block(&self) -> El {
        const SIZE: f32 = 160.;
        let block = col().items_center().px(20.).py(16.).gap(16.);
        let buttons = row().gap(8.).justify_center().flex_wrap();
        match &self.prefs.profile.photo {
            Photo::Chosen(jpeg, image) => {
                let jpeg = jpeg.clone();
                block
                    .child(
                        el().size(SIZE, SIZE)
                            .radius(SIZE / 2.)
                            .pixels_fit(&image.pixels, SurfaceFit::Fill),
                    )
                    .child(
                        buttons
                            .child(pill_button("photo-cancel", "Cancel", None).on_press(
                                |s: &mut Wasabi| {
                                    s.leave_profile();
                                },
                            ))
                            .child(
                                pill_button("photo-save", "Save photo", Some(theme::accent()))
                                    .on_press(move |s: &mut Wasabi| {
                                        s.save_photo(Some(jpeg.clone()))
                                    }),
                            ),
                    )
            }
            Photo::Picking => block
                .child(self.own_photo(SIZE))
                .child(muted("Choosing a photo…")),
            Photo::Saving => block.child(self.own_photo(SIZE)).child(muted("Saving…")),
            Photo::Unchanged if self.prefs.confirm == Some(Confirm::RemovePhoto) => block
                .child(self.own_photo(SIZE))
                .child(muted("Remove your profile photo?").wrap())
                .child(
                    buttons
                        .child(
                            pill_button("remove-cancel", "Cancel", None)
                                .on_press(|s: &mut Wasabi| s.prefs.confirm = None),
                        )
                        .child(
                            pill_button("remove-ok", "Remove", Some(theme::danger()))
                                .on_press(|s: &mut Wasabi| s.save_photo(None)),
                        ),
                ),
            Photo::Unchanged => block.child(self.own_photo(SIZE)).child(
                buttons
                    .child(
                        pill_button("photo-change", "Change photo", None)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.pick_photo(tx)),
                    )
                    .child(pill_button("photo-remove", "Remove photo", None).on_press(
                        |s: &mut Wasabi| {
                            s.prefs.profile.problem = None;
                            s.prefs.confirm = Some(Confirm::RemovePhoto);
                        },
                    )),
            ),
        }
    }

    /// A value with a pencil, or the box it's edited in.
    fn field(&self, field: Field, value: String) -> El {
        let state = &self.prefs.profile;
        let block = col().px(20.).py(10.).gap(4.).child(label(field.label()));
        if state.editing != Some(field) {
            let (key, name) = match field {
                Field::Name => ("edit-name", "Edit your name"),
                Field::About => ("edit-about", "Edit About"),
            };
            return block.child(
                row()
                    .center_y()
                    .gap(8.)
                    .child(
                        text(value)
                            .font(style(16., 400.))
                            .color(color(theme::text()))
                            .wrap_anywhere()
                            .grow(1.)
                            .min_w(0.),
                    )
                    .child(
                        round_button(key, name, Icon::Pencil)
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.edit_field(field, tx)),
                    ),
            );
        }
        let typed = state.input.text().trim();
        let over = typed.chars().count() > field.max();
        let refused = field.refuses(typed);
        block
            .child(
                row()
                    .center_y()
                    .gap(4.)
                    .child(col().grow(1.).min_w(0.).child(field_box(
                        state.input.view(|s| Some(&mut s.prefs.profile.input)),
                    )))
                    .when(!state.saving, |d| {
                        d.child(round_button("edit-cancel", "Cancel", Icon::X).on_press(
                            |s: &mut Wasabi| {
                                s.leave_profile();
                            },
                        ))
                        .child(
                            round_button("edit-save", "Save", Icon::Check)
                                .when(refused.is_some(), |d| d.opacity(0.4))
                                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.save_profile_field(tx)),
                        )
                    }),
            )
            .child(
                row()
                    .justify_end()
                    .gap(12.)
                    .when_some(refused, |d, why| {
                        d.child(text(why).font(SMALL).color(color(theme::danger())))
                    })
                    .when(state.saving, |d| {
                        d.child(text("Saving…").font(SMALL).color(color(theme::muted())))
                    })
                    .child(
                        text(format!("{}/{}", typed.chars().count(), field.max()))
                            .font(SMALL)
                            .color(color(if over {
                                theme::danger()
                            } else {
                                theme::muted()
                            })),
                    ),
            )
    }
}

fn label(label: &'static str) -> El {
    text(label).font(BODY).color(color(theme::accent()))
}

/// The file as a square JPEG, cut from its centre.
fn read_square(path: &Path) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .ok()?
        .take(crate::media::MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    square(&bytes)
}

fn square(bytes: &[u8]) -> Option<Vec<u8>> {
    // Decoded large, so a wide photo keeps its detail after the cut.
    let mut pixels = crate::media::decode_within(bytes, 4 * PHOTO)?;
    let (width, height) = pixels.dimensions();
    let side = width.min(height);
    let cut = image::imageops::crop(
        &mut pixels,
        (width - side) / 2,
        (height - side) / 2,
        side,
        side,
    )
    .to_image();
    let side = side.min(PHOTO);
    let small = image::imageops::resize(&cut, side, side, image::imageops::FilterType::Triangle);
    // JPEG has no see-through: what was, turns white.
    let flat = image::RgbImage::from_fn(side, side, |x, y| {
        let [r, g, b, a] = small.get_pixel(x, y).0;
        let over = |c: u8| ((u32::from(c) * u32::from(a) + 255 * u32::from(255 - a)) / 255) as u8;
        image::Rgb([over(r), over(g), over(b)])
    });
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 85)
        .write_image(&flat, side, side, image::ExtendedColorType::Rgb8)
        .ok()?;
    Some(jpeg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn photos_are_cut_to_a_centred_square() {
        // Red on the sides, blue in the middle.
        let wide = image::RgbaImage::from_fn(1800, 800, |x, _| {
            if (500..1300).contains(&x) {
                image::Rgba([0, 0, 255, 255])
            } else {
                image::Rgba([255, 0, 0, 255])
            }
        });
        let mut png = std::io::Cursor::new(Vec::new());
        wide.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let jpeg = square(png.get_ref()).unwrap();
        let out = image::load_from_memory(&jpeg).unwrap().to_rgb8();
        assert_eq!(out.dimensions(), (PHOTO, PHOTO));
        for x in [10, PHOTO - 10] {
            assert!(out.get_pixel(x, 320).0[2] > 200);
        }
        assert!(square(b"not a photo").is_none());
    }

    #[test]
    fn names_and_about_have_limits() {
        assert!(Field::Name.refuses("").is_some());
        assert!(Field::About.refuses("").is_none());
        assert!(Field::Name.refuses(&"é".repeat(NAME_MAX)).is_none());
        assert!(Field::Name.refuses(&"é".repeat(NAME_MAX + 1)).is_some());
    }
}
