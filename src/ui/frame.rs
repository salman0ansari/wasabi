//! Window placement and the draggable edges of the client-side frame.
use super::*;
use gpui::{Bounds, CursorStyle, MouseButton, ResizeEdge, WindowBounds};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Placement {
    x: Option<f32>,
    y: Option<f32>,
    width: f32,
    height: f32,
    maximized: bool,
    pub inbox: f32,
    pub info: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1360.,
            height: 920.,
            maximized: false,
            inbox: 376.,
            info: 356.,
        }
    }
}

impl Placement {
    fn path() -> Option<std::path::PathBuf> {
        Some(dirs::state_dir()?.join("wasabi/window.toml"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    fn fit(self, area: Bounds<gpui::Pixels>) -> Bounds<gpui::Pixels> {
        let width = px(self.width.max(760.)).min(area.size.width);
        let height = px(self.height.max(560.)).min(area.size.height);
        let coordinate = |value: Option<f32>, start, space: gpui::Pixels| {
            value
                .filter(|n| n.is_finite())
                .map(px)
                .unwrap_or(start + space / 2.)
                .clamp(start, start + space)
        };
        Bounds::new(
            point(
                coordinate(self.x, area.origin.x, area.size.width - width),
                coordinate(self.y, area.origin.y, area.size.height - height),
            ),
            size(width, height),
        )
    }

    pub fn bounds(self, cx: &gpui::App) -> WindowBounds {
        let saved = self.x.zip(self.y).map(|(x, y)| point(px(x), px(y)));
        let rect = cx
            .displays()
            .into_iter()
            .find(|d| saved.is_some_and(|p| d.bounds().contains(&p)))
            .or_else(|| cx.primary_display())
            .map(|d| self.fit(d.visible_bounds()))
            .unwrap_or_else(|| Bounds::centered(None, size(px(1360.), px(920.)), cx));
        if self.maximized {
            WindowBounds::Maximized(rect)
        } else {
            WindowBounds::Windowed(rect)
        }
    }

    pub fn capture(&mut self, window: &Window) {
        let state = window.window_bounds();
        self.maximized = matches!(state, WindowBounds::Maximized(_));
        if let WindowBounds::Windowed(b) = state {
            self.x = Some(b.origin.x.into());
            self.y = Some(b.origin.y.into());
            self.width = b.size.width.into();
            self.height = b.size.height.into();
        }
    }

    pub fn save(self) {
        let Some(path) = Self::path() else { return };
        let result = (|| -> anyhow::Result<()> {
            std::fs::create_dir_all(path.parent().unwrap())?;
            let tmp = path.with_extension("tmp");
            std::fs::write(&tmp, toml::to_string(&self)?)?;
            std::fs::rename(tmp, path)?;
            Ok(())
        })();
        if let Err(e) = result {
            log::warn!("Could not save window position: {e}");
        }
    }
}

pub fn drag() -> gpui::Div {
    div().on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count == 2 {
            window.zoom_window();
        } else {
            window.start_window_move();
        }
    })
}

pub fn edges() -> impl IntoIterator<Item = gpui::Div> {
    use ResizeEdge::*;
    [
        Top,
        Bottom,
        Left,
        Right,
        TopLeft,
        TopRight,
        BottomLeft,
        BottomRight,
    ]
    .map(|e| {
        let cursor = match e {
            Top | Bottom => CursorStyle::ResizeUpDown,
            Left | Right => CursorStyle::ResizeLeftRight,
            TopLeft | BottomRight => CursorStyle::ResizeUpLeftDownRight,
            _ => CursorStyle::ResizeUpRightDownLeft,
        };
        div()
            .absolute()
            .cursor(cursor)
            .when(matches!(e, Top | Bottom), |d| d.w_full().h(px(4.)))
            .when(matches!(e, Left | Right), |d| d.h_full().w(px(4.)))
            .when(!matches!(e, Top | Bottom | Left | Right), |d| {
                d.size(px(13.))
            })
            .when(matches!(e, Top | TopLeft | TopRight | Right | Left), |d| {
                d.top_0()
            })
            .when(matches!(e, Bottom | BottomLeft | BottomRight), |d| {
                d.bottom_0()
            })
            .when(matches!(e, Right | TopRight | BottomRight), |d| d.right_0())
            .when(
                matches!(e, Left | TopLeft | BottomLeft | Top | Bottom),
                |d| d.left_0(),
            )
            .on_mouse_down(MouseButton::Left, move |_, w, cx| {
                cx.stop_propagation();
                w.start_window_resize(e);
            })
    })
}

impl Wasabi {
    pub(crate) fn save_placement(&mut self, cx: &mut Context<Self>) {
        let state = self.placement;
        let timer = cx
            .background_executor()
            .timer(std::time::Duration::from_millis(400));
        self.pending_save = Some(cx.background_spawn(async move {
            timer.await;
            state.save();
        }));
    }
    /// The window was focused or left: online only while it's in use.
    pub(crate) fn set_looking(&mut self, looking: bool) {
        if !looking {
            self.stop_typing();
        }
        let _ = self.commands.send(Command::Presence(looking));
    }

    pub(crate) fn closed(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.placement.capture(window);
        self.placement.save();
        self.close_media();
        self.set_looking(false);
        if !self.keeps_running_when_closed() {
            cx.quit();
        }
    }

    pub(super) fn controls(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, name| {
            motion::button(id, cx)
                .size(px(29.))
                .rounded_full()
                .cursor_pointer()
                .flex()
                .justify_center()
                .items_center()
                .hover(move |d| {
                    if id == "close-window" {
                        d.bg(rgb(theme::danger())).text_color(rgb(0xffffff))
                    } else {
                        d.bg(rgb(theme::raised()))
                    }
                })
                .child(self.motion.icon(id, name, 15.))
        };
        div()
            .absolute()
            .top(px(17.))
            .right_0()
            .pr(px(12.))
            .pl_1()
            .when(self.motion.info.value > 0., |d| {
                d.occlude().bg(rgb(theme::panel()))
            })
            .flex()
            .items_center()
            .text_color(rgb(theme::muted()))
            .child(button("minimize-window", Icon::Minus).on_click(|_, w, _| w.minimize_window()))
            .child(
                button(
                    "maximize-window",
                    if window.is_maximized() {
                        Icon::Copy
                    } else {
                        Icon::Square
                    },
                )
                .on_click(|_, w, _| w.zoom_window()),
            )
            .child(
                button("close-window", Icon::X).on_click(cx.listener(|this, _, w, cx| {
                    this.closed(w, cx);
                    w.remove_window();
                })),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement_fits_a_smaller_display_after_undocking() {
        let small = Bounds::new(point(px(0.), px(24.)), size(px(1100.), px(740.)));
        let saved = Placement {
            x: Some(-1800.),
            y: Some(400.),
            ..Default::default()
        };
        assert_eq!(saved.fit(small), small);
    }
}
