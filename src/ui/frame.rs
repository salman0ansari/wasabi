//! Window placement and the draggable edges of the client-side frame.
use super::*;
use rune::{ResizeEdge, WindowPlacement};
use serde::{Deserialize, Serialize};

/// The smallest window, in points.
const MIN: (f32, f32) = (760., 560.);
/// The height of the title area where the system keeps a frame.
const TITLE: f32 = 29.;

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
    /// Physical pixels per point where the window last was.
    scale: f32,
}

impl Default for Placement {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            width: 1360.,
            height: 920.,
            maximized: false,
            inbox: 420.,
            info: 356.,
            scale: 1.,
        }
    }
}

impl Placement {
    fn path() -> Option<std::path::PathBuf> {
        // Only Linux has a folder for state.
        let folder = dirs::state_dir().or_else(dirs::data_local_dir)?;
        Some(folder.join("wasabi/window.toml"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| toml::from_str(&s).ok())
            .unwrap_or_default()
    }

    /// The content size to open with, in points.
    pub fn size(&self) -> (f32, f32) {
        (self.width.max(MIN.0), self.height.max(MIN.1))
    }

    /// Where to reopen the window, if anything was saved about that.
    pub fn saved(&self) -> Option<WindowPlacement> {
        let position = self
            .x
            .zip(self.y)
            .filter(|(x, y)| x.is_finite() && y.is_finite());
        if position.is_none() && !self.maximized {
            return None;
        }
        let (x, y) = position.unwrap_or_default();
        let scale = if self.scale.is_finite() && self.scale > 0. {
            self.scale
        } else {
            1.
        };
        let (width, height) = self.size();
        let physical = |n: f32| (n * scale).round();
        let position = (physical(x) as i32, physical(y) as i32);
        Some(WindowPlacement {
            position,
            content_position: position,
            content_size: (physical(width) as u32, physical(height) as u32),
            scale: f64::from(scale),
            maximized: self.maximized,
            ..Default::default()
        })
    }

    /// This placement moved and shrunk to fit a display's `area`; both are
    /// (x, y, width, height) in points.
    fn fit(self, area: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
        let (left, top, across, down) = area;
        let (width, height) = self.size();
        let (width, height) = (width.min(across), height.min(down));
        let coordinate = |value: Option<f32>, start: f32, space: f32| {
            value
                .filter(|n| n.is_finite())
                .unwrap_or(start + space / 2.)
                .clamp(start, start + space)
        };
        (
            coordinate(self.x, left, across - width),
            coordinate(self.y, top, down - height),
            width,
            height,
        )
    }

    /// Note where the window is now. A maximized or full-screen window keeps
    /// the frame it goes back to.
    fn capture(&mut self, window: &WindowPlacement) {
        if window.minimized {
            return;
        }
        self.maximized = window.maximized;
        if window.maximized || window.full_screen || window.scale.is_nan() || window.scale <= 0. {
            return;
        }
        let points = |n: f64| (n / window.scale) as f32;
        self.scale = window.scale as f32;
        self.x = Some(points(window.position.0.into()));
        self.y = Some(points(window.position.1.into()));
        self.width = points(window.content_size.0.into());
        self.height = points(window.content_size.1.into());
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

/// The window itself: the view draws the title area and window buttons.
pub(crate) fn window(app: rune::App<Wasabi>) -> rune::App<Wasabi> {
    let mut options = rune::WindowOptions::default();
    // Opaque, so Rune can draw the first frame without waiting for the
    // graphics card. A transparent window stays blank until then.
    options.min_size = Some(MIN);
    // Windows and macOS keep their own frame (shadow, snapping, the window
    // menu) under a title area of ours, with their buttons left out.
    options.borderless = cfg!(target_os = "linux");
    let app = app.window_options(options);
    if cfg!(target_os = "linux") {
        app
    } else {
        app.titlebar(rune::Titlebar::new(TITLE).controls(false))
    }
}

/// Pressing `element` moves the window; a double press maximizes it.
pub(crate) fn drag(element: El) -> El {
    element.window_drag()
}

/// The resize handles around a window that isn't maximized.
pub(crate) fn edges(floating: bool) -> Vec<El> {
    use ResizeEdge::*;
    if !floating {
        return Vec::new();
    }
    [
        North, South, West, East, NorthWest, NorthEast, SouthWest, SouthEast,
    ]
    .into_iter()
    .map(|edge| {
        let handle = el().key(format!("edge-{edge:?}")).window_resize(edge);
        match edge {
            North => handle.pin(Some(0.), Some(0.), Some(0.), None).h(4.),
            South => handle.pin(Some(0.), None, Some(0.), Some(0.)).h(4.),
            West => handle.pin(Some(0.), Some(0.), None, Some(0.)).w(4.),
            East => handle.pin(None, Some(0.), Some(0.), Some(0.)).w(4.),
            NorthWest => handle.pin(Some(0.), Some(0.), None, None).size(13., 13.),
            NorthEast => handle.pin(None, Some(0.), Some(0.), None).size(13., 13.),
            SouthWest => handle.pin(Some(0.), None, None, Some(0.)).size(13., 13.),
            SouthEast => handle.pin(None, None, Some(0.), Some(0.)).size(13., 13.),
        }
    })
    .collect()
}

impl Wasabi {
    /// Save the placement once it stops changing.
    pub(crate) fn save_placement(&mut self) {
        let state = self.placement;
        self.pending_save = Some(self.after(Duration::from_millis(400), move |_, _| state.save()));
    }

    /// The window moved, resized or was maximized.
    pub(crate) fn moved(&mut self, window: WindowPlacement, tx: &mut Tx) -> bool {
        // As it first opens: the display may be smaller than the one the
        // size was saved on.
        if self.pending_save.is_none()
            && !window.maximized
            && let Some(((x, y), (across, down))) = window.logical_work_area()
        {
            let (width, height) = self.placement.size();
            if width > across || height > down {
                let (_, _, width, height) = self.placement.fit((x as f32, y as f32, across, down));
                tx.resize_window((width, height));
                // Windows and macOS leave it where it opened, which can be
                // partly off a small screen.
                #[cfg(not(target_os = "linux"))]
                tx.center_window();
            }
        }
        self.placement.capture(&window);
        self.save_placement();
        false
    }

    /// Take the size from what was last drawn: some desktops never report
    /// where a window is.
    fn capture_drawn(&mut self) {
        self.placement.maximized = self.maximized.get();
        if !self.placement.maximized {
            (self.placement.width, self.placement.height) = self.window.get();
        }
    }

    /// The window was focused or left: online only while it's in use.
    pub(crate) fn set_looking(&mut self, looking: bool, _tx: &mut Tx) {
        self.focused = looking;
        media::set_focused(looking);
        self.float_call();
        if !looking {
            // The key coming up won't be seen from here on.
            self.talk(false);
            self.stop_typing();
            self.capture_drawn();
            self.save_placement();
        }
        let _ = self.commands.send(Command::Presence(looking));
    }

    pub(crate) fn closed(&mut self, tx: &mut Tx) {
        self.set_looking(false, tx);
        self.placement.save();
        self.close_media();
        // No visible rows in the tray. Keep messages and scroll anchors,
        // release the decoded pixels and any outstanding preview requests.
        self.pictures.reload();
        self.portraits.release_images();
        if !self.keeps_running_when_closed() {
            tx.quit();
        }
    }

    /// Minimise, maximise and close, in the top right corner.
    pub(super) fn controls(&self) -> El {
        let button = |id: &'static str, label: &'static str, name: Icon| {
            let close = id == "close-window";
            let glyph = icon(name, 15.);
            el().key(id)
                .size(29., 29.)
                .radius(14.5)
                .center()
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .press_scale(0.96)
                .hover_fill(color(if close {
                    theme::danger()
                } else {
                    theme::raised()
                }))
                .when(close, |d| d.hover_group())
                .child(if close {
                    glyph.group_color(color(0xffffff))
                } else {
                    glyph
                })
        };
        let maximize = if self.maximized.get() {
            Icon::Copy
        } else {
            Icon::Square
        };
        row()
            .key("window-controls")
            .pin(None, Some(17. + self.call_bar_height()), Some(0.), None)
            .pr(12.)
            .pl(4.)
            .center_y()
            .when(self.info.open, |d| d.hit().fill(color(theme::panel())))
            .child(
                button("minimize-window", "Minimise", Icon::Minus)
                    .on_press(|_: &mut Wasabi, tx: &mut Tx| tx.minimize()),
            )
            .child(
                button("maximize-window", "Maximise", maximize)
                    .on_press(|_: &mut Wasabi, tx: &mut Tx| tx.toggle_maximized()),
            )
            .child(
                // Closing runs `closed`.
                button("close-window", "Close", Icon::X)
                    .on_press(|_: &mut Wasabi, tx: &mut Tx| tx.close_window()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn placement_fits_a_smaller_display_after_undocking() {
        let small = (0., 24., 1100., 740.);
        let saved = Placement {
            x: Some(-1800.),
            y: Some(400.),
            ..Default::default()
        };
        assert_eq!(saved.fit(small), small);
    }
}
