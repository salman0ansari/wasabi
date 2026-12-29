//! The small window a call goes on in while wasabi's own isn't in use. It
//! stays above other programs' windows and can be moved by its picture.

use rune::{El, OverlayHandle, OverlaySpec, Pixels, SurfaceFit, col, el, row, text};

use super::call::{SPEAKING, round_action};
use super::portrait::placeholder;
use super::rt::{SMALL, When, color, style};
use super::{Icon, Wasabi, theme};

const WIDTH: f32 = 248.;
/// As a phone held sideways, and wasabi's own camera.
const PICTURE: f32 = WIDTH * 9. / 16.;

/// What the small window shows of a call.
#[derive(Clone)]
pub(super) struct Shown {
    pub seq: u64,
    pub chat: String,
    pub name: String,
    pub status: String,
    pub photo: Option<Pixels>,
    pub picture: Option<Pixels>,
    /// The picture is a screen: all of it is to be seen.
    pub screen: bool,
    pub speaking: bool,
    pub muted: bool,
}

impl Shown {
    /// Whether it would look the same. Pictures draw themselves.
    fn same(&self, other: &Shown) -> bool {
        self.seq == other.seq
            && self.name == other.name
            && self.status == other.status
            && self.photo.is_some() == other.photo.is_some()
            && self.picture.is_some() == other.picture.is_some()
            && self.screen == other.screen
            && self.speaking == other.speaking
            && self.muted == other.muted
    }
}

/// The small window's own state.
pub(crate) struct Small {
    app: rune::AppHandle<Wasabi>,
    shown: Option<Shown>,
}

/// Wasabi's end of it.
pub(crate) struct Float {
    window: OverlayHandle<Small>,
    shown: Option<Shown>,
}

impl Float {
    /// Show this, or nothing.
    pub(super) fn show(&mut self, shown: Option<Shown>) {
        match (&self.shown, &shown) {
            (None, None) => return,
            (Some(old), Some(new)) if old.same(new) => return,
            _ => {}
        }
        let (was, is) = (self.shown.is_some(), shown.is_some());
        self.shown = shown.clone();
        if is {
            self.window.update(move |s, _| s.shown = shown);
        }
        if is && !was {
            self.window.show();
        } else if was && !is {
            self.window.hide();
        }
    }
}

/// Make the small window ready, hidden, for the app to use.
pub(crate) fn attach(app: &mut rune::App<Wasabi>) {
    let main = app.handle();
    let spec = OverlaySpec::new("wasabi call", (WIDTH, PICTURE + 60.), view)
        .edge(rune::ScreenEdge::Top)
        .align(rune::Align::End)
        .margin(48.)
        .inset(24.)
        .interactive(true)
        .fit_content_height()
        // Not on the screen we may be sharing, where the system can leave
        // it out.
        .options(rune::OverlayOptions {
            exclude_from_capture: true,
            ..Default::default()
        })
        .release_gpu_when_hidden();
    let small = Small {
        app: main.clone(),
        shown: None,
    };
    let window = app.overlay(spec, small);
    main.update(move |s, _| {
        s.float = Some(Float {
            window,
            shown: None,
        });
    });
}

/// Back to the call in wasabi's window.
fn return_to_call(small: &mut Small) {
    small.app.open();
    small.app.update(|s, tx| s.return_to_call(tx));
}

fn view(small: &Small, _: &mut rune::Cx<Small>) -> El {
    let Some(shown) = &small.shown else {
        return el();
    };
    let seq = shown.seq;
    let muted = shown.muted;
    let top = match &shown.picture {
        Some(picture) => el()
            .key("float-picture")
            .size(WIDTH, PICTURE)
            .fill(color(0x000000))
            .label(format!("Video of {}", shown.name))
            .pixels_fit(
                picture,
                if shown.screen {
                    SurfaceFit::Fit
                } else {
                    SurfaceFit::Fill
                },
            )
            .window_drag_only(),
        None => el().h(0.),
    };
    let face = match &shown.photo {
        Some(photo) => el()
            .size(36., 36.)
            .radius(18.)
            .pixels_fit(photo, SurfaceFit::Fill),
        None => placeholder(&shown.chat, &shown.name, 36.),
    };
    let button = |key, label, name, fill, tint| round_action(key, label, name, 32., fill, tint);
    let bar = row()
        .w(WIDTH)
        .h(60.)
        .px(10.)
        .gap(8.)
        .center_y()
        .child(
            row()
                .key("float-who")
                .grow(1.)
                .min_w(0.)
                .h_full()
                .gap(8.)
                .center_y()
                .window_drag_only()
                .child(face)
                .child(
                    col()
                        .min_w(0.)
                        .shrink()
                        .child(
                            text(shown.name.clone())
                                .font(style(13., 600.))
                                .color(color(theme::text()))
                                .truncate(),
                        )
                        .child(
                            text(shown.status.clone())
                                .font(SMALL)
                                .color(color(theme::muted()))
                                .truncate(),
                        ),
                ),
        )
        .child(
            button(
                "float-mute",
                if muted { "Unmute" } else { "Mute" },
                if muted { Icon::MicOff } else { Icon::Mic },
                if muted {
                    theme::text()
                } else {
                    theme::raised()
                },
                if muted { theme::panel() } else { theme::text() },
            )
            .on_press(move |s: &mut Small| {
                s.app.update(move |s, _| s.mute_call(seq, !muted));
            }),
        )
        .child(
            button(
                "float-open",
                "Return to the call",
                Icon::Maximize2,
                theme::raised(),
                theme::text(),
            )
            .on_press(return_to_call),
        )
        .child(
            button(
                "float-hang-up",
                "Hang up",
                Icon::PhoneOff,
                theme::danger(),
                0xffffff,
            )
            .on_press(move |s: &mut Small| s.app.update(move |s, _| s.hang_up(seq))),
        );
    col()
        .key("float")
        .w(WIDTH)
        .radius(16.)
        .clip_rounded(16.)
        .fill(color(theme::panel()))
        .role("dialog")
        .label("Call")
        .child(top)
        .child(bar)
        .child(
            el().pin(Some(0.), Some(0.), Some(0.), Some(0.))
                .radius(16.)
                .when(shown.speaking, |d| d.border(2., color(SPEAKING)))
                .when(!shown.speaking, |d| d.border(1., color(theme::border()))),
        )
}
