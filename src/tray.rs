//! The tray icon (freedesktop StatusNotifierItem), on its own thread.

use futures::channel::mpsc::UnboundedSender;
use ksni::TrayMethods;

#[derive(Debug, Clone, Copy)]
pub enum TrayEvent {
    Open,
    Quit,
}

struct Tray {
    events: UnboundedSender<TrayEvent>,
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "wasabi".into()
    }

    fn title(&self) -> String {
        "wasabi".into()
    }

    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![icon(32), icon(64)]
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.events.unbounded_send(TrayEvent::Open);
    }

    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        vec![
            StandardItem {
                label: "Open wasabi".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.events.unbounded_send(TrayEvent::Open);
                }),
                ..Default::default()
            }
            .into(),
            ksni::MenuItem::Separator,
            StandardItem {
                label: "Quit".into(),
                activate: Box::new(|t: &mut Self| {
                    let _ = t.events.unbounded_send(TrayEvent::Quit);
                }),
                ..Default::default()
            }
            .into(),
        ]
    }
}

/// Show the tray icon. Returns false if the desktop has no tray to show it
/// in; closing the window must then quit, or wasabi would be unreachable.
pub fn start(events: UnboundedSender<TrayEvent>) -> bool {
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

/// A filled circle in wasabi green, as ARGB32 (network byte order).
fn icon(size: i32) -> ksni::Icon {
    let r = size as f32 / 2.0;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = x as f32 + 0.5 - r;
            let dy = y as f32 + 0.5 - r;
            // Soft 1px edge.
            let alpha = ((r - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0) * 255.0) as u8;
            data.extend_from_slice(&[alpha, 0x9b, 0xd3, 0x5a]);
        }
    }
    ksni::Icon {
        width: size,
        height: size,
        data,
    }
}
