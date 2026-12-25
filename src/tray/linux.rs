//! The tray icon (freedesktop StatusNotifierItem), on its own thread.

use futures::channel::mpsc::UnboundedSender;
use ksni::TrayMethods;

use crate::AppEvent;
use crate::ui::Wasabi;

struct Tray {
    events: UnboundedSender<AppEvent>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "wasabi".into()
    }

    fn title(&self) -> String {
        "wasabi".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        [24, 32, 64].into_iter().filter_map(icon).collect()
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.unbounded_send(AppEvent::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Open wasabi".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.events.unbounded_send(AppEvent::Open);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.events.unbounded_send(AppEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Show the tray icon. Returns false if the desktop has no tray to show it
/// in; closing the window must then quit, or wasabi would be unreachable.
pub fn start(events: UnboundedSender<AppEvent>) -> bool {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("wasabi-tray".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    log::warn!("tray: no runtime: {e}");
                    let _ = ready_tx.send(false);
                    return;
                }
            };
            rt.block_on(async move {
                match (Tray { events }).spawn().await {
                    Ok(_handle) => {
                        let _ = ready_tx.send(true);
                        // Keep the tray (and this thread) alive for the app's lifetime.
                        std::future::pending::<()>().await;
                    }
                    Err(e) => {
                        log::warn!("no tray available: {e}");
                        let _ = ready_tx.send(false);
                    }
                }
            });
        });
    spawned.is_ok()
        && ready_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap_or(false)
}

/// Nothing to add to the app: the tray runs on its own.
pub fn attach(app: rune::App<Wasabi>, _events: UnboundedSender<AppEvent>) -> rune::App<Wasabi> {
    app
}

/// The app icon as the tray wants it: ARGB32, network byte order.
fn icon(size: u32) -> Option<ksni::Icon> {
    let mut data = crate::icon::rgba(size)?.into_raw();
    for pixel in data.as_chunks_mut::<4>().0 {
        pixel.rotate_right(1);
    }
    Some(ksni::Icon {
        width: size as i32,
        height: size as i32,
        data,
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_icon_is_opaque_inside_and_clear_at_the_corners() {
        let icon = super::icon(32).unwrap();
        assert_eq!(icon.data.len(), 32 * 32 * 4);
        let alpha = |x: usize, y: usize| icon.data[(y * 32 + x) * 4];
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(16, 16), 255);
    }
}
