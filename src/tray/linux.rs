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

    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        let _ = self.events.unbounded_send(AppEvent::TrayAvailable(false));
        true // Keep listening for the desktop to bring its tray back.
    }

    fn watcher_online(&self) {
        let _ = self.events.unbounded_send(AppEvent::TrayAvailable(true));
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

/// Tray registration can take seconds if D-Bus is busy. Let the window
/// open independently and report readiness through the normal event queue.
pub fn attach(app: rune::App<Wasabi>, events: UnboundedSender<AppEvent>) -> rune::App<Wasabi> {
    if let Err(e) = std::thread::Builder::new()
        .name("wasabi-tray".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    log::warn!("tray: no runtime: {e}");
                    return;
                }
            };
            rt.block_on(async move {
                let tray = Tray {
                    events: events.clone(),
                };
                match tray.spawn().await {
                    Ok(_handle) => {
                        let _ = events.unbounded_send(AppEvent::TrayAvailable(true));
                        std::future::pending::<()>().await;
                    }
                    Err(e) => log::warn!("no tray available: {e}"),
                }
            });
        })
    {
        log::warn!("could not start the tray: {e}");
    }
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
    fn desktop_can_remove_and_restore_its_tray() {
        use super::{AppEvent, Tray};
        use ksni::Tray as _;
        let (events, mut rx) = futures::channel::mpsc::unbounded();
        let tray = Tray { events };
        assert!(tray.watcher_offline(ksni::OfflineReason::No));
        tray.watcher_online();
        assert!(matches!(rx.try_recv(), Ok(AppEvent::TrayAvailable(false))));
        assert!(matches!(rx.try_recv(), Ok(AppEvent::TrayAvailable(true))));
    }

    #[test]
    fn the_icon_is_opaque_inside_and_clear_at_the_corners() {
        let icon = super::icon(32).unwrap();
        assert_eq!(icon.data.len(), 32 * 32 * 4);
        let alpha = |x: usize, y: usize| icon.data[(y * 32 + x) * 4];
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(16, 16), 255);
    }
}
